// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.turn_policies.compaction.PerIterationCompactionPolicy`:
//! the crate's policy (`turn_policies::compaction`) over the host's objects.
//!
//! A host builds the policy with its own `compact` (an async generator of
//! events), `protect_index` and `prompt_tokens`, and applies it to a turn
//! whose `engine` is its own object. The policy is the crate's: it reads
//! `engine.rc`, asks `engine.needs_emergency_compaction()` /
//! `engine.needs_compaction()`, reads and writes the engine's
//! `compaction_backoff_left` / `compaction_backoff_prompt_tokens`, and drives
//! the host's `compact` with the reference's keywords, forwarding its events
//! and reading the tokens off its `compaction_completed`. `apply(turn)` is an
//! async generator of those events. Anything else of `ITurnState` is not
//! read by this policy and answers `UnbuiltError`.

use std::sync::Arc;

use futures::future::BoxFuture;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use serde_json::{Map, Value};

use protocore::contracts::interrupt::PendingInterrupt;
use protocore::contracts::runtime_constants::SharedLoopConstants;
use protocore::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnFlagsCell};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::CallCx;
use protocore::ports::history::HistorySnapshot;
use protocore::ports::policy::TurnState;
use protocore::ports::{PortError, PortFuture};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::turn_policies::compaction::{
    CompactRequest, PerIterationCompactionPolicy as Policy,
};
use protocore::runtime::turn_policies::{DriveSink, EventSink, NativeTurnPolicy, PolicyStop};
use protocore::runtime::usage::TokenUsage;

use crate::compat::host::drive_of;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::rt::host_error::port_error_from_py;
use crate::rt::turn_stream::TurnStream;

const MODULE: &str = "protocore.runtime.turn_policies.compaction";

fn unread(what: &str) -> PortError {
    crate::rt::gil::py_enter(|py| {
        port_error_from_py(
            py,
            crate::surface::unbuilt::UnbuiltError::new_err(format!(
                "{MODULE}.PerIterationCompactionPolicy reading engine.{what} of a host's engine is \
                 not built yet: the policy reads only the members it needs"
            )),
        )
    })
}

fn no_drive() -> PortError {
    PortError::exception(
        ["builtins.RuntimeError", "builtins.Exception"],
        "a host's engine is read only in a drive of the binding",
    )
}

/// A sync read or write of the host's engine, on the consuming task.
fn on_host<T: Send + 'static>(
    cx: &CallCx,
    engine: &Arc<Py<PyAny>>,
    call: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T> + Send + 'static,
) -> Result<T, PortError> {
    let Some(drive) = drive_of(cx) else {
        return Err(no_drive());
    };
    let engine = engine.clone();
    let slot: Arc<LevelLock<Option<T>>> = Arc::new(LevelLock::new(Level::Cell, None));
    let put = slot.clone();
    drive.inline_blocking(
        move |py| {
            let value = call(engine.bind(py))?;
            put.with(|held| *held = Some(value));
            Ok(py.None())
        },
        |_py, _value| Ok(()),
    )?;
    let value = slot.with(Option::take);
    value.ok_or_else(no_drive)
}

/// The host's engine object as the policy reads it.
struct HostEngine(Arc<Py<PyAny>>);

impl TurnState for HostEngine {
    fn history(&self, cx: &CallCx) -> Result<HistorySnapshot, PortError> {
        let messages = on_host(cx, &self.0, |e| {
            crate::bind::context_manager::common::messages_of(&e.getattr("history")?)
        })?;
        Ok(messages.into_iter().collect())
    }
    fn set_history(&self, _: &CallCx, _: HistorySnapshot) -> Result<(), PortError> {
        Err(unread("history ="))
    }
    fn state(&self, _: &CallCx) -> Result<LoopState, PortError> {
        Err(unread("state"))
    }
    fn set_state(&self, _: &CallCx, _: LoopState) -> Result<(), PortError> {
        Err(unread("state ="))
    }
    fn compaction_backoff_left(&self, cx: &CallCx) -> Result<i64, PortError> {
        on_host(cx, &self.0, |e| {
            e.getattr("compaction_backoff_left")?.extract()
        })
    }
    fn set_compaction_backoff_left(&self, cx: &CallCx, value: i64) -> Result<(), PortError> {
        on_host(cx, &self.0, move |e| {
            e.setattr("compaction_backoff_left", value)
        })
    }
    fn compaction_backoff_prompt_tokens(&self, cx: &CallCx) -> Result<i64, PortError> {
        on_host(cx, &self.0, |e| {
            e.getattr("compaction_backoff_prompt_tokens")?.extract()
        })
    }
    fn set_compaction_backoff_prompt_tokens(
        &self,
        cx: &CallCx,
        value: i64,
    ) -> Result<(), PortError> {
        on_host(cx, &self.0, move |e| {
            e.setattr("compaction_backoff_prompt_tokens", value)
        })
    }
    fn rc(&self, cx: &CallCx) -> Result<SharedLoopConstants, PortError> {
        on_host(cx, &self.0, |e| {
            crate::types::runtime_constants::snapshot_of(&e.getattr("rc")?)
        })
    }
    fn stop_requested(&self, _: &CallCx) -> Result<bool, PortError> {
        Err(unread("stop_requested"))
    }
    fn is_terminal(&self, _: &CallCx) -> Result<bool, PortError> {
        Err(unread("is_terminal"))
    }
    fn total_usage(&self, _: &CallCx) -> Result<TokenUsage, PortError> {
        Err(unread("total_usage"))
    }
    fn transition_to(&self, _: &CallCx, _: LoopState) -> Result<(), PortError> {
        Err(unread("transition_to"))
    }
    fn turn_id(&self, _: &CallCx) -> Result<String, PortError> {
        Err(unread("turn_id"))
    }
    fn prompt_text(&self, _: &CallCx, _: &str, _: Map<String, Value>) -> Result<String, PortError> {
        Err(unread("prompt_text"))
    }
    fn persist_snapshot<'a>(&'a self, _: &CallCx) -> PortFuture<'a, ()> {
        protocore::ports::ready(Err(unread("persist_snapshot")))
    }
    fn mark_pending_approval(
        &self,
        _: &CallCx,
        _: &str,
        _: &str,
        _: Option<Map<String, Value>>,
    ) -> Result<PendingInterrupt, PortError> {
        Err(unread("mark_pending_approval"))
    }
    fn needs_compaction(&self, cx: &CallCx) -> Result<bool, PortError> {
        on_host(cx, &self.0, |e| {
            e.call_method0("needs_compaction")?.is_truthy()
        })
    }
    fn needs_emergency_compaction(&self, cx: &CallCx) -> Result<bool, PortError> {
        on_host(cx, &self.0, |e| {
            e.call_method0("needs_emergency_compaction")?.is_truthy()
        })
    }
    fn forget_tool_name(&self, _: &CallCx, _: &str) -> Result<(), PortError> {
        Err(unread("forget_tool_name"))
    }
    fn release_interrupt(&self, _: &CallCx, _: &str) -> Result<(), PortError> {
        Err(unread("release_interrupt"))
    }
}

const NEXT: &std::ffi::CStr = c"async def _next(agen):\n    try:\n        return True, await agen.__anext__()\n    except StopAsyncIteration:\n        return False, None\n";

fn next_helper(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static CELL: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    let made = CELL.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        let file: String = py.import("protocore._rs")?.getattr("__file__")?.extract()?;
        let file =
            std::ffi::CString::new(file).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(py, NEXT, &file, c"protocore._rs._policy_next")?;
        Ok(module.getattr("_next")?.unbind())
    })?;
    Ok(made.bind(py))
}

/// The policy as the host built it.
#[pyclass(
    name = "PerIterationCompactionPolicy",
    module = "protocore.runtime.turn_policies.compaction"
)]
pub(crate) struct PyPerIterationCompactionPolicy {
    compact: Arc<Py<PyAny>>,
    protect_index: Arc<Py<PyAny>>,
    prompt_tokens: Arc<Py<PyAny>>,
}

#[pymethods]
impl PyPerIterationCompactionPolicy {
    #[new]
    #[pyo3(signature = (*, compact, protect_index, prompt_tokens))]
    fn new(compact: Py<PyAny>, protect_index: Py<PyAny>, prompt_tokens: Py<PyAny>) -> Self {
        Self {
            compact: Arc::new(compact),
            protect_index: Arc::new(protect_index),
            prompt_tokens: Arc::new(prompt_tokens),
        }
    }

    #[classattr]
    fn name() -> &'static str {
        Policy::NAME
    }

    /// `frozenset({TurnCoordinate.iteration_end})`, read off an instance: the
    /// enum is the facade's, which is not importable while the extension
    /// itself is being built.
    #[getter]
    fn coordinates(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let coordinate = crate::bind::leaves::facade_attr(
            py,
            "protocore.contracts.turn_policy",
            "TurnCoordinate",
        )?
        .getattr("iteration_end")?;
        Ok(pyo3::types::PyFrozenSet::new(py, [coordinate])?
            .into_any()
            .unbind())
    }

    /// `async for event in policy.apply(turn)`.
    fn apply(&self, py: Python<'_>, turn: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let engine = Arc::new(turn.getattr("engine")?.unbind());
        let stream = Py::new(
            py,
            TurnStream::new(Box::new(Apply {
                ports: crate::rt::callable::no_ports(py),
                engine,
                compact: self.compact.clone(),
                protect_index: self.protect_index.clone(),
                prompt_tokens: self.prompt_tokens.clone(),
            })),
        )?;
        Ok(super::loop_strategies::plan_events(py)?
            .call1((stream,))?
            .unbind())
    }
}

/// One application of the policy, as a drive.
struct Apply {
    ports: Arc<arc_swap::ArcSwap<protocore::ports::Ports>>,
    engine: Arc<Py<PyAny>>,
    compact: Arc<Py<PyAny>>,
    protect_index: Arc<Py<PyAny>>,
    prompt_tokens: Arc<Py<PyAny>>,
}

impl TurnBody for Apply {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let Apply {
            ports,
            engine,
            compact,
            protect_index,
            prompt_tokens,
        } = *self;
        Box::pin(async move {
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = CallCx::new(scope, ports, drive.id(), String::new(), String::new());
            let tokens_engine = engine.clone();
            let prompt: protocore::runtime::turn_policies::compaction::PromptTokens =
                Arc::new(move |cx, _| {
                    let function = prompt_tokens.clone();
                    on_host(cx, &tokens_engine, move |e| {
                        function.bind(e.py()).call1((e,))?.extract::<i64>()
                    })
                });
            let index_engine = engine.clone();
            // `protect_index(engine.history)` raising is the policy's error:
            // the closure has no error channel, so it is kept here and raised
            // by the compactor, which the policy calls right after it.
            let index_failure: Arc<LevelLock<Option<PortError>>> =
                Arc::new(LevelLock::new(Level::Cell, None));
            let failed = index_failure.clone();
            let protect: protocore::runtime::turn_policies::compaction::BatchProtectIndex =
                Arc::new(move |_| {
                    crate::rt::gil::py_enter(|py| {
                        let engine = index_engine.bind(py);
                        match engine
                            .getattr("history")
                            .and_then(|h| protect_index.bind(py).call1((h,)))
                            .and_then(|i| i.extract::<Option<i64>>())
                        {
                            Ok(index) => index,
                            Err(error) => {
                                let error = port_error_from_py(py, error);
                                failed.with(|held| *held = Some(error));
                                None
                            }
                        }
                    })
                });
            let compact_engine = engine.clone();
            let compactor: protocore::runtime::turn_policies::compaction::Compactor =
                Arc::new(move |cx, _state, request: CompactRequest<'_>, out| {
                    let compact = compact.clone();
                    let engine = compact_engine.clone();
                    let reason = request.reason.to_owned();
                    let (force, protect) = (request.force, request.protect_tail_from_index);
                    let index_failure = index_failure.clone();
                    Box::pin(async move {
                        if let Some(error) = index_failure.with(Option::take) {
                            return Err(PolicyStop::Port(error));
                        }
                        let generator = on_host(cx, &engine, move |e| {
                            let kwargs = PyDict::new(e.py());
                            kwargs.set_item("force", force)?;
                            kwargs.set_item("reason", reason)?;
                            kwargs.set_item("protect_tail_from_index", protect)?;
                            Ok(compact.bind(e.py()).call((e,), Some(&kwargs))?.unbind())
                        })?;
                        let generator = Arc::new(generator);
                        loop {
                            let Some(drive) = drive_of(cx) else {
                                return Err(PolicyStop::Port(no_drive()));
                            };
                            let agen = generator.clone();
                            let next = drive
                                .inline(
                                    move |py| {
                                        Ok(next_helper(py)?.call1((agen.bind(py),))?.unbind())
                                    },
                                    |py, value| {
                                        (|| -> PyResult<_> {
                                            let pair = value.cast::<PyTuple>()?;
                                            if !pair.get_item(0)?.is_truthy()? {
                                                return Ok(None);
                                            }
                                            crate::rt::callable::turn_event_from_py(
                                                &pair.get_item(1)?,
                                            )
                                            .map(Some)
                                        })()
                                        .map_err(|e| port_error_from_py(py, e))
                                    },
                                )
                                .await
                                .map_err(PolicyStop::Port)?;
                            match next {
                                Some(event) => out.emit(event).await?,
                                None => return Ok(()),
                            }
                        }
                    })
                });
            let policy = Policy::new(compactor, protect, prompt);
            let turn = TurnContext::new(
                Arc::new(HostEngine(engine)),
                TurnFlagsCell::new(protocore::contracts::turn_policy::TurnFlags::default()),
                TurnCoordinate::IterationEnd,
            );
            let mut sink = DriveSink::new(&cx);
            let sink: &mut dyn EventSink = &mut sink;
            match policy.apply(&cx, &turn, sink).await {
                Ok(()) => Ok(None),
                Err(PolicyStop::Closed) => Err(TurnFailure::Closed),
                Err(PolicyStop::Port(err)) => Err(TurnFailure::Port(err)),
            }
        })
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyPerIterationCompactionPolicy>()?;
    Ok(())
}
