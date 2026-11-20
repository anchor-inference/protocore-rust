// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_dispatch_tool(engine, tool_call, **options)` and
//! `_replay_recorded_tool_outcomes(engine)` of `protocore.runtime.query`:
//! async generators over the native engine. The crate's coroutine runs as
//! a drive of its own; what it yields goes through the drive to the host,
//! and the generator hands each event on as it arrives.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::types::{SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL, ToolCall};
use protocore::ports::DriveScope;
use protocore::runtime::query::dispatch::{
    DispatchToolOptions, RoundSink, dispatch_tool_with, replay_recorded_tool_outcomes,
};
use protocore::runtime::query_engine::{QueryEngine, TurnError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

use crate::bind::leaves::add_function;
use crate::compat::convert::model_from_host;
use crate::engine::view::native_engine;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::rt::turn_stream::TurnStream;
use crate::surface::unbuilt::{UnbuiltError, note_unbuilt_hit};

const MODULE: &str = "protocore.runtime.query";

enum Call {
    Dispatch {
        tool_call: ToolCall,
        options: DispatchToolOptions,
    },
    Replay,
    ResumeApproved {
        tool_call: ToolCall,
    },
    ResumeInterrupts {
        resolutions:
            indexmap::IndexMap<String, protocore::contracts::interrupt::InterruptResolution>,
        allow_partial: bool,
    },
    RedispatchExternal,
}

struct EngineCall {
    engine: QueryEngine,
    call: Option<Call>,
}

fn failure_of(error: TurnError) -> TurnFailure {
    match error {
        TurnError::Port(err) => TurnFailure::Port(err),
        TurnError::Cancelled => TurnFailure::Cancelled,
        TurnError::Closed => TurnFailure::Closed,
        TurnError::Unbuilt { area, what } => TurnFailure::Raise(Box::new(move |_py| {
            note_unbuilt_hit();
            UnbuiltError::new_err(format!(
                "{what} is not built yet: its native translation (area {area}) has not landed \
                 in this wheel"
            ))
        })),
        other => {
            let message = other.to_string();
            TurnFailure::Raise(Box::new(move |_py| {
                pyo3::exceptions::PyRuntimeError::new_err(message)
            }))
        }
    }
}

impl TurnBody for EngineCall {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let EngineCall { engine, call } = *self;
        Box::pin(async move {
            let scope: Arc<dyn DriveScope> = drive.clone();
            let mut cx = engine.call_cx(scope, drive.id());
            let result = match call.expect("an engine call runs once") {
                Call::Dispatch { tool_call, options } => {
                    let mut sink = RoundSink::new();
                    dispatch_tool_with(&engine, &cx, &tool_call, &mut sink, options).await
                }
                Call::Replay => replay_recorded_tool_outcomes(&engine, &mut cx).await,
                Call::ResumeApproved { tool_call } => {
                    protocore::runtime::query::resume::resume_approved_tool(
                        &engine, &mut cx, &tool_call,
                    )
                    .await
                }
                Call::ResumeInterrupts {
                    resolutions,
                    allow_partial,
                } => {
                    protocore::runtime::query::resume::resume_interrupts(
                        &engine,
                        &mut cx,
                        &resolutions,
                        allow_partial,
                    )
                    .await
                }
                Call::RedispatchExternal => {
                    protocore::runtime::query::resume::redispatch_external_calls(&engine, &mut cx)
                        .await
                }
            };
            result.map(|()| None).map_err(failure_of)
        })
    }
}

/// `async for item in stream`: the native stream as a Python async
/// generator, opened at the first step and closed on every way out.
fn generator(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let code = c"async def _engine_events(open_stream):\n    turn = open_stream()\n    try:\n        while True:\n            try:\n                event = await turn.next()\n            except StopAsyncIteration:\n                return\n            yield event\n    finally:\n        await turn.close()\n";
        let module =
            super::dispatcher::helper_module(py, code, c"protocore._rs._engine_events")?;
        Ok(module.getattr("_engine_events")?.unbind())
    })?;
    Ok(made.bind(py))
}

/// Opens the native stream once, at the generator's first step.
#[pyclass]
struct Opener {
    engine: QueryEngine,
    call: Option<Call>,
}

#[pymethods]
impl Opener {
    fn __call__(&mut self, py: Python<'_>) -> PyResult<Py<TurnStream>> {
        let call = self.call.take();
        Py::new(
            py,
            TurnStream::new(Box::new(EngineCall {
                engine: self.engine.clone(),
                call,
            })),
        )
    }
}

fn open(py: Python<'_>, engine: QueryEngine, call: Call) -> PyResult<Py<PyAny>> {
    let opener = Py::new(
        py,
        Opener {
            engine,
            call: Some(call),
        },
    )?;
    Ok(generator(py)?.call1((opener,))?.unbind())
}

/// `_dispatch_tool(engine, tool_call, *, preapproved=False,
/// synthetic_recovery=False, synthetic_recovery_kind=..., keep_truncated_tail=False)`.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, *, preapproved=false, synthetic_recovery=false, synthetic_recovery_kind=None, keep_truncated_tail=false))]
fn _dispatch_tool(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    preapproved: bool,
    synthetic_recovery: bool,
    synthetic_recovery_kind: Option<String>,
    keep_truncated_tail: bool,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let tool_call: ToolCall = model_from_host(tool_call, "protocore.contracts.types.ToolCall")?;
    let kind = synthetic_recovery_kind
        .unwrap_or_else(|| SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL.to_owned());
    let options = DispatchToolOptions {
        preapproved,
        synthetic_recovery: synthetic_recovery.then_some(kind),
        keep_truncated_tail,
    };
    open(py, native, Call::Dispatch { tool_call, options })
}

/// `_dispatch_tool_preapproved(engine, tool_call)`: a call the gate already
/// let through once, dispatched again without asking it twice.
#[pyfunction]
fn _dispatch_tool_preapproved(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let tool_call: ToolCall = model_from_host(tool_call, "protocore.contracts.types.ToolCall")?;
    let options = DispatchToolOptions {
        preapproved: true,
        ..DispatchToolOptions::default()
    };
    open(py, native, Call::Dispatch { tool_call, options })
}

/// `redispatch_external_calls(engine)`: every parked external call handed
/// to its tool again.
#[pyfunction]
fn redispatch_external_calls(py: Python<'_>, engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    open(py, native, Call::RedispatchExternal)
}

/// `_replay_recorded_tool_outcomes(engine)`.
#[pyfunction]
fn _replay_recorded_tool_outcomes(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    open(py, native, Call::Replay)
}

// ---- the batch helpers of the parallel dispatch ------------------------------------------

/// What an awaitable over the engine hands back, made on the loop's thread.
enum Answer {
    Nothing,
    Drained {
        tool_call: Py<PyAny>,
        events: Vec<protocore::runtime::events::envelope::TurnEvent>,
        outcome: Box<protocore::runtime::tool_dispatch::DispatchOutcome>,
    },
    Predicate(Option<protocore::runtime::query::dispatch::HookMatch>),
}

impl crate::rt::drive::IntoPy for Answer {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match *self {
            Answer::Nothing => Ok(py.None()),
            Answer::Drained {
                tool_call,
                events,
                outcome,
            } => drained_to_py(py, &tool_call, events, *outcome),
            Answer::Predicate(None) => Ok(py.None()),
            Answer::Predicate(Some(matcher)) => {
                Ok(Py::new(py, HookPredicate { matcher })?.into_any())
            }
        }
    }
}

fn drained_to_py(
    py: Python<'_>,
    tool_call: &Py<PyAny>,
    events: Vec<protocore::runtime::events::envelope::TurnEvent>,
    outcome: protocore::runtime::tool_dispatch::DispatchOutcome,
) -> PyResult<Py<PyAny>> {
    let items = pyo3::types::PyList::empty(py);
    for event in events {
        items.append(crate::bind::leaves::events::turn_event_to_py(py, event)?)?;
    }
    let outcome = super::dispatcher::outcome_to_py(py, tool_call, outcome)?;
    Ok(
        pyo3::types::PyTuple::new(py, [items.into_any().unbind(), outcome])?
            .into_any()
            .unbind(),
    )
}

/// `predicate(tool_name)`: whether any enabled PreToolUse hook could match.
#[pyclass(frozen)]
struct HookPredicate {
    matcher: protocore::runtime::query::dispatch::HookMatch,
}

#[pymethods]
impl HookPredicate {
    fn __call__(&self, tool_name: &str) -> bool {
        self.matcher.could_match(tool_name)
    }
}

enum Job {
    RecordBatch(Vec<ToolCall>),
    Drain {
        tool_call: ToolCall,
        host_call: Py<PyAny>,
        dispatch_order: Option<usize>,
        dispatch_group: Option<String>,
        permit: Option<Arc<protocore::runtime::subagent_budget::SharedSubagentTreePermit>>,
    },
    Predicate,
    Discard,
}

struct EngineAwait {
    engine: QueryEngine,
    job: Option<Job>,
}

fn no_events(
    _py: Python<'_>,
    _event: protocore::runtime::events::envelope::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(pyo3::exceptions::PyRuntimeError::new_err(
        "this coroutine yields no events",
    ))
}

impl TurnBody for EngineAwait {
    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let EngineAwait { engine, job } = *self;
        Box::pin(async move {
            use protocore::runtime::query::dispatch::{
                discard_answered_tool_outcomes, drain_dispatch_tool_deferred,
                pre_tool_use_match_predicate, record_batch_tool_intents,
            };
            let scope: Arc<dyn DriveScope> = drive.clone();
            let mut cx = engine.call_cx(scope, drive.id());
            // The run state is read from the host's object first and
            // written back after, as `_dispatch_tool` does.
            let state = engine.run_state();
            if let Err(error) = state.pull_from_host(&cx) {
                return Err(TurnFailure::Port(error));
            }
            let answer = match job.expect("an engine coroutine runs once") {
                Job::RecordBatch(calls) => record_batch_tool_intents(&engine, &cx, &calls)
                    .await
                    .map(|()| Answer::Nothing),
                Job::Drain {
                    tool_call,
                    host_call,
                    dispatch_order,
                    dispatch_group,
                    permit,
                } => drain_dispatch_tool_deferred(
                    engine.clone(),
                    engine.call_cx(drive.clone(), drive.id()),
                    tool_call,
                    dispatch_order,
                    dispatch_group,
                    permit,
                )
                .await
                .map(|(events, outcome)| Answer::Drained {
                    tool_call: host_call,
                    events,
                    outcome: Box::new(outcome),
                }),
                Job::Predicate => pre_tool_use_match_predicate(&engine, &cx)
                    .await
                    .map(Answer::Predicate),
                Job::Discard => discard_answered_tool_outcomes(&engine, &mut cx)
                    .await
                    .map(|()| Answer::Nothing),
            };
            let pushed = state.push_to_host(&cx);
            match (answer, pushed) {
                (Err(error), _) => Err(failure_of(error)),
                (Ok(_), Err(error)) => Err(TurnFailure::Port(error)),
                (Ok(answer), Ok(())) => {
                    Ok(Some(Box::new(answer) as Box<dyn crate::rt::drive::IntoPy>))
                }
            }
        })
    }
}

fn awaitable(py: Python<'_>, engine: QueryEngine, job: Job) -> PyResult<Py<PyAny>> {
    Ok(crate::rt::host_awaitable::host_awaitable(
        py,
        Box::new(EngineAwait {
            engine,
            job: Some(job),
        }),
    )?
    .into_any())
}

/// `_record_batch_tool_intents(engine, tool_calls)`.
#[pyfunction]
fn _record_batch_tool_intents(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    tool_calls: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let calls: Vec<ToolCall> = tool_calls
        .try_iter()?
        .map(|c| c.and_then(|c| model_from_host(&c, "protocore.contracts.types.ToolCall")))
        .collect::<PyResult<_>>()?;
    awaitable(py, native, Job::RecordBatch(calls))
}

/// `_drain_dispatch_tool_deferred(engine, tool_call, *, dispatch_order=None,
/// dispatch_group=None, tree_permit=None)`.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, *, dispatch_order=None, dispatch_group=None, tree_permit=None))]
fn _drain_dispatch_tool_deferred(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    dispatch_order: Option<usize>,
    dispatch_group: Option<String>,
    tree_permit: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    // A permit of the native `SubagentTreeBudget` is the crate's own
    // shared permit; any other object is one the crate cannot drive.
    let permit = match tree_permit.filter(|p| !p.is_none()) {
        None => None,
        Some(permit) => match permit.cast::<crate::bind::leaves::budgets::PySubagentTreePermit>() {
            Ok(native) => Some(native.get().native()),
            Err(_) => {
                note_unbuilt_hit();
                return Err(UnbuiltError::new_err(
                    "_drain_dispatch_tool_deferred with a tree_permit that is not the native \
                     SubagentTreePermit is not built yet: its native translation (area \
                     dispatch) has not landed in this wheel",
                ));
            }
        },
    };
    let native = native_engine(engine)?;
    let call: ToolCall = model_from_host(tool_call, "protocore.contracts.types.ToolCall")?;
    awaitable(
        py,
        native,
        Job::Drain {
            tool_call: call,
            host_call: tool_call.clone().unbind(),
            dispatch_order,
            dispatch_group,
            permit,
        },
    )
}

/// `_synthesize_delegation_error_result(engine, tool_call, exc)`.
#[pyfunction]
fn _synthesize_delegation_error_result(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    exc: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let call: ToolCall = model_from_host(tool_call, "protocore.contracts.types.ToolCall")?;
    let class_name = exc.get_type().name()?.to_string();
    let detail = exc.str()?.to_string();
    let (events, outcome) = protocore::runtime::query::dispatch::synthesize_delegation_error_result(
        &native,
        &call,
        &class_name,
        &detail,
    );
    drained_to_py(py, &tool_call.clone().unbind(), events, outcome)
}

/// `_pre_tool_use_match_predicate(engine)`.
#[pyfunction]
fn _pre_tool_use_match_predicate(py: Python<'_>, engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    awaitable(py, native, Job::Predicate)
}

/// `_discard_answered_tool_outcomes(engine)` (`query.py:11433`): a
/// coroutine that forgets the stored outcomes history now answers.
#[pyfunction]
fn _discard_answered_tool_outcomes(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    awaitable(py, native, Job::Discard)
}

/// `resume_approved_tool(engine, tool_call)` (`query.py:12815`).
#[pyfunction]
fn resume_approved_tool(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let tool_call: ToolCall = model_from_host(tool_call, "protocore.contracts.types.ToolCall")?;
    open(py, native, Call::ResumeApproved { tool_call })
}

/// `resume_interrupts(engine, resolutions, *, allow_partial=False)`
/// (`query.py:12616`).
#[pyfunction]
#[pyo3(signature = (engine, resolutions, *, allow_partial=false))]
fn resume_interrupts(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    resolutions: &Bound<'_, PyAny>,
    allow_partial: bool,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let mut map = indexmap::IndexMap::new();
    for pair in resolutions.call_method0("items")?.try_iter()? {
        let (key, value): (String, Bound<'_, PyAny>) = pair?.extract()?;
        match crate::types::contracts::interrupt::read_resolution(&value)? {
            Some(mut read) => {
                // The corrected arguments themselves, not only that there are some.
                let updated = value.getattr("updated_input")?;
                if !updated.is_none() {
                    read.updated_input = Some(
                        <serde_json::Map<String, serde_json::Value> as crate::compat::convert::FromHost>::from_host(
                            &updated,
                        )?,
                    );
                }
                map.insert(key, read);
            }
            None => {
                return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "resume_interrupts: {} is not an interrupt resolution",
                    value.repr()?
                )));
            }
        }
    }
    open(
        py,
        native,
        Call::ResumeInterrupts {
            resolutions: map,
            allow_partial,
        },
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_dispatch_tool, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_replay_recorded_tool_outcomes, &ns)?,
    )?;
    for function in [
        wrap_pyfunction!(_record_batch_tool_intents, &ns)?,
        wrap_pyfunction!(_drain_dispatch_tool_deferred, &ns)?,
        wrap_pyfunction!(_synthesize_delegation_error_result, &ns)?,
        wrap_pyfunction!(_pre_tool_use_match_predicate, &ns)?,
        wrap_pyfunction!(_discard_answered_tool_outcomes, &ns)?,
        wrap_pyfunction!(resume_approved_tool, &ns)?,
        wrap_pyfunction!(resume_interrupts, &ns)?,
        wrap_pyfunction!(_dispatch_tool_preapproved, &ns)?,
        wrap_pyfunction!(redispatch_external_calls, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
