// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A consultation of the turn policies the host makes itself:
//! `_turn_at(engine, flags, coordinate, ...)` (`query.py:1024`), the
//! core's set `_CORE_TURN_POLICIES` (`query.py:13740`) and the terminal
//! nudge built from the host's callables (`TerminalNudgePolicy`,
//! `ForcedTerminalCall`, `turn_policies/terminal_nudge.py`).
//!
//! `apply(turn)` reads the facade's `TurnContext` into the crate's, runs
//! the crate's policies as a drive of the engine `turn.engine` (their
//! events yielded as they happen), and writes what they wrote into the
//! host's `turn` as they go: before each event reaches the consumer, and
//! once more when the drive ends, the flags into `turn.flags` in place and
//! the outcome into `turn.outcome` - in place while it is the same outcome,
//! and as a new object where the reference assigns one (a fresh outcome
//! before each policy of the set, the consultation's granted one after it).
//! A callback of the context the crate cannot call on the host's turn (a
//! cancel checkpoint or a repeat probe other than the default) is a loud
//! `UnbuiltError`.

use std::sync::Arc;

use protocore::contracts::turn_policy::{
    TurnContext, TurnCoordinate, TurnDirective, TurnFlags, TurnFlagsCell, TurnOutcomeCell,
    TurnPolicyOutcome,
};
use protocore::contracts::types::ToolCall;
use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::query::terminal as core;
use protocore::runtime::turn_policies::EventSource;
use protocore::runtime::turn_policies::terminal_nudge::{
    ForcedTerminalCall, TerminalNudgePolicy, complete_with_reason,
};
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyList, PyModule};

use crate::compat::convert::{
    enum_to_host, enum_value, facade_class, model_from_host, model_to_host,
};
use crate::engine::view::native_engine;
use crate::native_dataclass;
use crate::rt::callable::{
    HostFn, HostRun, event_source, maybe_str_fn, run_fn, state_change_emitter,
};
use crate::rt::host_error::port_error_from_py;
use crate::surface::namespace;
use crate::surface::unbuilt::UnbuiltError;

use super::engine_gens::{After, EachEvent, events_reporting};

const QUERY: &str = "protocore.runtime.query";
const CONTRACT: &str = "protocore.contracts.turn_policy";
const NUDGE: &str = "protocore.runtime.turn_policies.terminal_nudge";
const TOOL_CALL: &str = "protocore.contracts.types.ToolCall";

native_dataclass!(
    PyForcedTerminalCall,
    "ForcedTerminalCall",
    "protocore.runtime.turn_policies.terminal_nudge"
);

// ---- the facade's dataclasses <-> the crate's ---------------------------------------

fn flags_from_host(flags: &Bound<'_, PyAny>) -> PyResult<TurnFlags> {
    Ok(TurnFlags {
        assistant_message_idx: flags.getattr("assistant_message_idx")?.extract()?,
        terminal_yielded: flags.getattr("terminal_yielded")?.is_truthy()?,
        backstop_armed: flags.getattr("backstop_armed")?.is_truthy()?,
        approval_pending: flags.getattr("approval_pending")?.is_truthy()?,
        terminal_tool_completed: flags.getattr("terminal_tool_completed")?.is_truthy()?,
        terminal_nudge_used: flags.getattr("terminal_nudge_used")?.is_truthy()?,
    })
}

fn flags_into_host(flags: &TurnFlags, target: &Bound<'_, PyAny>) -> PyResult<()> {
    target.setattr("assistant_message_idx", flags.assistant_message_idx)?;
    target.setattr("terminal_yielded", flags.terminal_yielded)?;
    target.setattr("backstop_armed", flags.backstop_armed)?;
    target.setattr("approval_pending", flags.approval_pending)?;
    target.setattr("terminal_tool_completed", flags.terminal_tool_completed)?;
    target.setattr("terminal_nudge_used", flags.terminal_nudge_used)?;
    Ok(())
}

fn tool_calls_from_host(calls: &Bound<'_, PyAny>) -> PyResult<Vec<ToolCall>> {
    calls
        .try_iter()?
        .map(|c| model_from_host::<ToolCall>(&c?, TOOL_CALL))
        .collect()
}

fn outcome_from_host(outcome: &Bound<'_, PyAny>) -> PyResult<TurnPolicyOutcome> {
    let directive: TurnDirective = enum_value(&outcome.getattr("directive")?)?
        .parse()
        .map_err(pyo3::exceptions::PyValueError::new_err)?;
    let budget = outcome.getattr("turn_budget")?;
    let calls = outcome.getattr("tool_calls")?;
    Ok(TurnPolicyOutcome {
        directive,
        extra_turn: outcome.getattr("extra_turn")?.is_truthy()?,
        turn_budget: if budget.is_none() {
            None
        } else {
            Some(budget.extract()?)
        },
        rebuild_context: outcome.getattr("rebuild_context")?.is_truthy()?,
        reason: outcome.getattr("reason")?.extract()?,
        tool_calls: if calls.is_none() {
            None
        } else {
            Some(tool_calls_from_host(&calls)?)
        },
    })
}

/// Write `outcome` into the facade's `TurnPolicyOutcome` object `target`.
fn outcome_into_host(outcome: &TurnPolicyOutcome, target: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = target.py();
    target.setattr(
        "directive",
        enum_to_host(
            py,
            &format!("{CONTRACT}.TurnDirective"),
            outcome.directive.as_str(),
        )?,
    )?;
    target.setattr("extra_turn", outcome.extra_turn)?;
    target.setattr("turn_budget", outcome.turn_budget)?;
    target.setattr("rebuild_context", outcome.rebuild_context)?;
    target.setattr("reason", &outcome.reason)?;
    match &outcome.tool_calls {
        Some(calls) => {
            let list = PyList::empty(py);
            for call in calls {
                list.append(model_to_host(py, TOOL_CALL, call)?)?;
            }
            target.setattr("tool_calls", list)?;
        }
        None => target.setattr("tool_calls", py.None())?,
    }
    Ok(())
}

/// Whether `value` is the function the facade's `TurnContext` defaults a
/// callback field to.
fn is_default(value: &Bound<'_, PyAny>, default: &str) -> PyResult<bool> {
    let py = value.py();
    let module = py.import(CONTRACT)?;
    Ok(match module.getattr(default) {
        Ok(found) => value.is(&found),
        Err(_) => false,
    })
}

fn error_of(value: &Bound<'_, PyAny>) -> protocore::ports::PortError {
    port_error_from_py(value.py(), PyErr::from_value(value.clone()))
}

/// The crate's context for the facade's `turn` on the native `engine`.
fn native_turn(
    turn: &Bound<'_, PyAny>,
    engine: &protocore::runtime::query_engine::QueryEngine,
) -> PyResult<TurnContext> {
    let coordinate: TurnCoordinate = enum_value(&turn.getattr("coordinate")?)?
        .parse()
        .map_err(pyo3::exceptions::PyValueError::new_err)?;
    let mut native = TurnContext::new(
        engine.turn_state(),
        TurnFlagsCell::new(flags_from_host(&turn.getattr("flags")?)?),
        coordinate,
    );
    native.outcome = TurnOutcomeCell::new(outcome_from_host(&turn.getattr("outcome")?)?);
    native.text_emitted = turn.getattr("text_emitted")?.is_truthy()?;
    native.reasoning_emitted = turn.getattr("reasoning_emitted")?.is_truthy()?;
    native.terminal_tool_finished = turn.getattr("terminal_tool_finished")?.is_truthy()?;
    native.turn_budget = turn.getattr("turn_budget")?.extract()?;
    let stored = turn.getattr("stored_stream_error")?;
    if !stored.is_none() {
        let (error, kind): (Bound<'_, PyAny>, String) = stored.extract()?;
        native.stored_stream_error = Some((error_of(&error), kind));
    }
    native.tool_calls_pending = turn.getattr("tool_calls_pending")?.is_truthy()?;
    native.pending_tool_calls = tool_calls_from_host(&turn.getattr("pending_tool_calls")?)?;
    native.finish_reason = turn.getattr("finish_reason")?.extract()?;
    let stream_error = turn.getattr("stream_error")?;
    if !stream_error.is_none() {
        native.stream_error = Some(error_of(&stream_error));
    }
    native.reasoning_chars = turn.getattr("reasoning_chars")?.extract()?;
    native.tool_results_ready = turn.getattr("tool_results_ready")?.is_truthy()?;
    native.dispatched_tools = turn.getattr("dispatched_tools")?.is_truthy()?;
    let record = turn.getattr("record_partial_attempt")?;
    if !is_default(&record, "_do_nothing")? {
        let record = HostFn::new(&record);
        // What the host's callback raises leaves the policy, as it does in
        // the reference, before the policy changes anything after it.
        native.record_partial_attempt = Some(Arc::new(move || {
            record.call_value::<()>(None, crate::compat::convert::Args::new())
        }));
    }
    for (field, default) in [
        ("cancel_checkpoint", "_no_events"),
        ("stream_repeat_guard", "_nothing_repeated"),
    ] {
        if !is_default(&turn.getattr(field)?, default)? {
            return Err(UnbuiltError::new_err(format!(
                "TurnContext.{field} of a consultation the host makes is not built yet: the \
                 native policies are not handed the host's {field}"
            )));
        }
    }
    Ok(native)
}

/// The state a consultation reached: the flags, the outcome and the cell
/// `turn.outcome` is.
type Reached = (TurnFlags, TurnOutcomeCell);

/// What a consultation wrote so far, for the host's objects: told before
/// each event (`core::ConsultationReport`) and once more when the drive
/// ends.
type Left = Arc<LevelLock<Option<Reached>>>;

/// Writes what the consultation reached into the host's `turn`: the flags
/// in place; the outcome in place while `turn.outcome` is the cell the host
/// object was last written from, else as a new `TurnPolicyOutcome` assigned
/// to `turn.outcome` - as the reference assigns a fresh outcome before each
/// policy and the consultation's granted one after it.
struct WriteBack {
    turn: Py<PyAny>,
    left: Left,
    /// The cell the host's `turn.outcome` object stands for now.
    written: LevelLock<TurnOutcomeCell>,
}

impl WriteBack {
    fn new(turn: &Bound<'_, PyAny>, native: &TurnContext) -> (Arc<Self>, Left) {
        let left: Left = Arc::new(LevelLock::new(Level::Cell, None));
        let me = Arc::new(Self {
            turn: turn.clone().unbind(),
            left: left.clone(),
            written: LevelLock::new(Level::Cell, native.outcome.clone()),
        });
        (me, left)
    }

    fn write(&self, py: Python<'_>) -> PyResult<()> {
        let Some((flags, cell)) = self.left.with(|slot| slot.clone()) else {
            return Ok(());
        };
        let outcome = cell.snapshot();
        let turn = self.turn.bind(py);
        flags_into_host(&flags, &turn.getattr("flags")?)?;
        if self.written.with(|written| written.same_cell(&cell)) {
            return outcome_into_host(&outcome, &turn.getattr("outcome")?);
        }
        let made = facade_class(py, &format!("{CONTRACT}.TurnPolicyOutcome"))?.call0()?;
        outcome_into_host(&outcome, &made)?;
        turn.setattr("outcome", made)?;
        let displaced = self
            .written
            .with(|written| std::mem::replace(written, cell));
        drop(displaced);
        Ok(())
    }

    /// Before each event and once the drive ended.
    fn hooks(self: &Arc<Self>) -> (After, EachEvent) {
        let each: EachEvent = {
            let me = self.clone();
            Arc::new(move |py| me.write(py))
        };
        let me = self.clone();
        (Box::new(move |py| me.write(py)), each)
    }
}

/// The report the crate makes before each event: kept in `left`.
fn report_into(left: &Left) -> core::ConsultationReport {
    let left = left.clone();
    Arc::new(move |(flags, cell)| {
        let reached = (flags.clone(), cell.clone());
        let displaced = left.with(|slot| slot.replace(reached));
        drop(displaced);
    })
}

/// What the consultation reached when its drive ended. A consumer that
/// closed the generator (`aclose`, `break`) stopped it at the event it had,
/// as the reference's `GeneratorExit` stops a policy at its `yield`: the
/// host keeps what was written before that event.
fn left_at_end(
    ran: &Result<(), protocore::runtime::query_engine::TurnError>,
    turn: &TurnContext,
    left: &Left,
) {
    if matches!(
        ran,
        Err(protocore::runtime::query_engine::TurnError::Closed)
    ) {
        return;
    }
    let reached = (turn.flags.snapshot(), turn.outcome.clone());
    let displaced = left.with(|slot| slot.replace(reached));
    drop(displaced);
}

/// `async for evt in policy.apply(turn)` for the crate's policy `make`
/// builds for the engine of the host's `turn`: its events yielded as they
/// happen, what it writes into the turn's flags and outcome written into
/// the host's `turn` as it goes.
pub(crate) fn apply_native(
    turn: &Bound<'_, PyAny>,
    make: impl FnOnce(
        &protocore::runtime::query_engine::QueryEngine,
    ) -> PyResult<Arc<dyn protocore::runtime::turn_policies::NativeTurnPolicy>>,
) -> PyResult<Py<PyAny>> {
    let owner = turn.getattr("engine")?;
    let engine = native_engine(&owner)?;
    let native = native_turn(turn, &engine)?;
    let policy = make(&engine)?;
    let (write_back, left) = WriteBack::new(turn, &native);
    let (after, each) = write_back.hooks();
    events_reporting(
        &owner,
        engine,
        Box::new(move |_engine, cx| {
            Box::pin(async move {
                let ran =
                    core::apply_policy_reporting(&cx, &*policy, &native, report_into(&left)).await;
                left_at_end(&ran, &native, &left);
                ran.map(|()| None)
            })
        }),
        Some(after),
        Some(each),
    )
}

// ---- _turn_at -------------------------------------------------------------------------

/// `_turn_at(engine, flags, coordinate, *, ...)` (`query.py:1024`): one
/// consultation's context, the facade's `TurnContext`.
#[pyfunction]
#[pyo3(signature = (
    engine, flags, coordinate, *,
    turn_budget = 0,
    stored_stream_error = None,
    text_emitted = false,
    reasoning_emitted = false,
    reasoning_chars = 0,
    tool_calls_pending = false,
    tool_results_ready = false,
    record_partial_attempt = None,
    terminal_tool_finished = false,
    dispatched_tools = false,
    pending_tool_calls = None,
    finish_reason = String::new(),
    stream_error = None,
    cancel_checkpoint = None,
    stream_repeat_guard = None,
))]
#[allow(clippy::too_many_arguments)]
fn _turn_at<'py>(
    engine: &Bound<'py, PyAny>,
    flags: &Bound<'py, PyAny>,
    coordinate: &Bound<'py, PyAny>,
    turn_budget: i64,
    stored_stream_error: Option<Bound<'py, PyAny>>,
    text_emitted: bool,
    reasoning_emitted: bool,
    reasoning_chars: i64,
    tool_calls_pending: bool,
    tool_results_ready: bool,
    record_partial_attempt: Option<Bound<'py, PyAny>>,
    terminal_tool_finished: bool,
    dispatched_tools: bool,
    pending_tool_calls: Option<Bound<'py, PyAny>>,
    finish_reason: String,
    stream_error: Option<Bound<'py, PyAny>>,
    cancel_checkpoint: Option<Bound<'py, PyAny>>,
    stream_repeat_guard: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    let kw = PyDict::new(py);
    kw.set_item("engine", engine)?;
    kw.set_item("flags", flags)?;
    kw.set_item("coordinate", coordinate)?;
    kw.set_item("turn_budget", turn_budget)?;
    kw.set_item("stored_stream_error", stored_stream_error)?;
    kw.set_item("text_emitted", text_emitted)?;
    kw.set_item("reasoning_emitted", reasoning_emitted)?;
    kw.set_item("reasoning_chars", reasoning_chars)?;
    kw.set_item("tool_calls_pending", tool_calls_pending)?;
    kw.set_item("tool_results_ready", tool_results_ready)?;
    kw.set_item("terminal_tool_finished", terminal_tool_finished)?;
    kw.set_item("dispatched_tools", dispatched_tools)?;
    match pending_tool_calls {
        Some(calls) => kw.set_item("pending_tool_calls", calls)?,
        None => kw.set_item("pending_tool_calls", pyo3::types::PyTuple::empty(py))?,
    }
    kw.set_item("finish_reason", finish_reason)?;
    kw.set_item("stream_error", stream_error)?;
    if let Some(record) = record_partial_attempt {
        kw.set_item("record_partial_attempt", record)?;
    }
    let turn = facade_class(py, &format!("{CONTRACT}.TurnContext"))?.call((), Some(&kw))?;
    if let Some(checkpoint) = cancel_checkpoint {
        turn.setattr("cancel_checkpoint", checkpoint)?;
    }
    if let Some(guard) = stream_repeat_guard {
        turn.setattr("stream_repeat_guard", guard)?;
    }
    Ok(turn)
}

// ---- _CORE_TURN_POLICIES --------------------------------------------------------------

/// `_CORE_TURN_POLICIES`: the core's policies over the engine of the turn
/// they are consulted on.
#[pyclass(name = "_CoreTurnPolicies", module = "protocore.runtime.query", frozen)]
struct CoreTurnPolicies;

#[pymethods]
impl CoreTurnPolicies {
    /// `async for evt in _CORE_TURN_POLICIES.apply(turn)`.
    fn apply(&self, turn: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let owner = turn.getattr("engine")?;
        let engine = native_engine(&owner)?;
        let mut native = native_turn(turn, &engine)?;
        let (write_back, left) = WriteBack::new(turn, &native);
        let (after, each) = write_back.hooks();
        events_reporting(
            &owner,
            engine,
            Box::new(move |engine, cx| {
                Box::pin(async move {
                    let ran = core::apply_core_policies_reporting(
                        &engine,
                        &cx,
                        &mut native,
                        report_into(&left),
                    )
                    .await;
                    left_at_end(&ran, &native, &left);
                    ran.map(|()| None)
                })
            }),
            Some(after),
            Some(each),
        )
    }

    /// The rest of the reference's `TurnPolicyRegistry` (`policies`, `at`,
    /// `merged_with`): the core's policies are the crate's, not objects a
    /// host can be handed, so a read of one is a loud `UnbuiltError` - which
    /// `hasattr` passes on rather than answering `False` - and any other
    /// name is the usual `AttributeError`.
    fn __getattr__(&self, name: &str) -> PyResult<Py<PyAny>> {
        if REGISTRY_API.contains(&name) {
            crate::surface::unbuilt::note_unbuilt_hit();
            return Err(UnbuiltError::new_err(format!(
                "_CORE_TURN_POLICIES.{name} is not built yet: the core's turn policies are the \
                 native ones, which are not handed to the host as policy objects"
            )));
        }
        Err(pyo3::exceptions::PyAttributeError::new_err(format!(
            "'_CoreTurnPolicies' object has no attribute '{name}'"
        )))
    }
}

/// The members of `TurnPolicyRegistry` (`turn_policies/__init__.py:112`)
/// beside `apply`.
const REGISTRY_API: [&str; 3] = ["policies", "at", "merged_with"];

// ---- TerminalNudgePolicy --------------------------------------------------------------

/// `TerminalNudgePolicy(*, required, append, state_change, forced)`: the
/// crate's policy over the host's callables, made for each consultation
/// with the run it is consulted on.
#[pyclass(
    name = "TerminalNudgePolicy",
    module = "protocore.runtime.turn_policies.terminal_nudge",
    frozen
)]
struct PyTerminalNudgePolicy {
    required: Py<PyAny>,
    append: Py<PyAny>,
    state_change: Py<PyAny>,
    forced: Py<PyAny>,
}

crate::gc::gc_class!(PyTerminalNudgePolicy {
    traverse: [required, append, state_change, forced]
});

/// `forced.complete(engine, reason)` for each reason the policy completes
/// with, as the crate's `complete`.
fn complete_source(
    py: Python<'_>,
    complete: &Bound<'_, PyAny>,
    run: &HostRun,
) -> PyResult<protocore::runtime::turn_policies::terminal_nudge::CompleteWithReason> {
    use protocore::runtime::forced_terminal::{REASON_EXHAUSTED, REASON_UNAVAILABLE};
    let mut sources: Vec<(&'static str, EventSource)> = Vec::new();
    for reason in [REASON_EXHAUSTED, REASON_UNAVAILABLE] {
        let complete = complete.clone().unbind();
        let bound = PyCFunction::new_closure(py, None, None, move |args, _kw| {
            let py = args.py();
            complete
                .bind(py)
                .call1((args.get_item(0)?, reason))
                .map(Bound::unbind)
        })?;
        sources.push((
            reason,
            event_source(HostFn::new(bound.as_any()), run.clone()),
        ));
    }
    Ok(complete_with_reason(
        move |cx, state, reason, out| match sources.iter().find(|(r, _)| *r == reason) {
            Some((_, source)) => source(cx, state, out),
            None => {
                let reason = reason.to_owned();
                Box::pin(async move {
                    Err(protocore::runtime::turn_policies::PolicyStop::Port(
                        protocore::ports::PortError::exception(
                            [
                                "builtins.ValueError",
                                "builtins.Exception",
                                "builtins.BaseException",
                            ],
                            format!("no completion for the reason {reason:?}"),
                        ),
                    ))
                })
            }
        },
    ))
}

impl PyTerminalNudgePolicy {
    fn native(&self, py: Python<'_>, run: &Bound<'_, PyAny>) -> PyResult<TerminalNudgePolicy> {
        let run = HostRun(Arc::new(run.clone().unbind()));
        let f = |obj: &Py<PyAny>| HostFn::new(obj.bind(py));
        let forced = self.forced.bind(py);
        let field = |name: &str| -> PyResult<HostFn> { Ok(HostFn::new(&forced.getattr(name)?)) };
        let calls = ForcedTerminalCall {
            answer_delivered: run_fn(field("answer_delivered")?, run.clone()),
            tool_registered: run_fn(field("tool_registered")?, run.clone()),
            arm: run_fn(field("arm")?, run.clone()),
            armed: run_fn(field("armed")?, run.clone()),
            release: run_fn(field("release")?, run.clone()),
            question_pending: run_fn(field("question_pending")?, run.clone()),
            working_again: run_fn(field("working_again")?, run.clone()),
            work_requested: run_fn(field("work_requested")?, run.clone()),
            write_first_before_sealing: run_fn(field("write_first_before_sealing")?, run.clone()),
            slot_taken: run_fn(field("slot_taken")?, run.clone()),
            charge: run_fn(field("charge")?, run.clone()),
            set_mode: maybe_str_fn(field("set_mode")?, run.clone()),
            exhausted: run_fn(field("exhausted")?, run.clone()),
            complete: complete_source(py, &forced.getattr("complete")?, &run)?,
        };
        Ok(TerminalNudgePolicy::new(
            run_fn(f(&self.required), run.clone()),
            run_fn(f(&self.append), run.clone()),
            state_change_emitter(f(&self.state_change), run.clone()),
            calls,
        ))
    }
}

#[pymethods]
impl PyTerminalNudgePolicy {
    #[new]
    #[pyo3(signature = (*, required, append, state_change, forced))]
    fn new(
        required: Py<PyAny>,
        append: Py<PyAny>,
        state_change: Py<PyAny>,
        forced: Py<PyAny>,
    ) -> Self {
        Self {
            required,
            append,
            state_change,
            forced,
        }
    }

    #[classattr]
    fn name() -> &'static str {
        TerminalNudgePolicy::NAME
    }

    /// `async for evt in policy.apply(turn)`.
    fn apply(slf: &Bound<'_, Self>, turn: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = turn.py();
        let owner = turn.getattr("engine")?;
        let policy = slf.get().native(py, &owner)?;
        apply_native(turn, move |_| Ok(Arc::new(policy)))
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, QUERY)?;
    ns.add_function(wrap_pyfunction!(_turn_at, &ns)?)?;
    ns.add_class::<CoreTurnPolicies>()?;
    ns.add("_CORE_TURN_POLICIES", Py::new(m.py(), CoreTurnPolicies)?)?;
    let nudge = namespace::module(m, NUDGE)?;
    nudge.add_class::<PyForcedTerminalCall>()?;
    nudge.add_class::<PyTerminalNudgePolicy>()?;
    // `coordinates = frozenset({TurnCoordinate.turn_start,
    // TurnCoordinate.finish_nudge})`, a class attribute.
    crate::bind::policies::class_coordinates::install(
        &m.py().get_type::<PyTerminalNudgePolicy>(),
        &["turn_start", "finish_nudge"],
    )?;
    Ok(())
}
