// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `policy.apply(turn)` of a policy class the host built, on the facade's
//! `TurnContext` the host hands it.
//!
//! The reference's `apply` is an async generator over `turn`: nothing runs
//! until its first step, it reads `turn.engine` and the fields of the turn as
//! it goes, and it writes `turn.flags.<x>` and `turn.outcome.<x>` in place.
//! Here the first step reads the turn into the crate's `TurnContext` (the
//! engine as [`HostEngine`], the turn's callbacks as calls of the host's
//! objects), runs the crate's policy built from the host's callables, and
//! writes what changed in the turn's flags, outcome and stored failure back
//! into the host's objects before every event goes out and when the policy
//! returns or raises - so a consumer that stops after an event reads what the
//! reference's policy had written by then.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::turn_policy::{
    TurnContext, TurnCoordinate, TurnDirective, TurnFlags, TurnFlagsCell, TurnOutcomeCell,
    TurnPolicyOutcome,
};
use protocore::exec::emitter::Closed;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::PortError;
use protocore::ports::contract::TurnEvent;
use protocore::ports::drive::CallCx;
use protocore::runtime::turn_policies::{DriveSink, EventSink, NativeTurnPolicy, PolicyStop};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use super::host_engine::{HostEngine, on_host};
use super::host_fns::{HostCtx, tool_calls_of};
use crate::compat::convert::{Args, enum_to_host, enum_value, model_to_host};
use crate::compat::stream::HostStream;
use crate::rt::callable::HostFn;
use crate::rt::drive::{Drive, DriveResult, EventToPy, TurnBody, TurnFailure};
use crate::rt::host_error::{port_error_from_py, port_error_into_py};
use crate::rt::turn_stream::TurnStream;

const CONTRACT: &str = "protocore.contracts.turn_policy";
const TOOL_CALL: &str = "protocore.contracts.types.ToolCall";

/// Builds the crate's policy from the host's policy object for one
/// application, with the GIL held.
pub(crate) type Build = Box<
    dyn FnOnce(&Bound<'_, PyAny>, &HostCtx, &TurnContext) -> PyResult<Arc<dyn NativeTurnPolicy>>
        + Send,
>;

/// What the turn holds that the policy may change, as last written to the
/// host's objects.
#[derive(Clone, PartialEq)]
struct Written {
    flags: TurnFlags,
    outcome: TurnPolicyOutcome,
    stored: Option<(String, String)>,
}

fn flags_from_host(flags: &Bound<'_, PyAny>) -> PyResult<TurnFlags> {
    Ok(TurnFlags {
        assistant_message_idx: flags.getattr("assistant_message_idx")?.extract()?,
        terminal_yielded: flags.getattr("terminal_yielded")?.is_truthy()?,
        backstop_armed: flags.getattr("backstop_armed")?.is_truthy()?,
        message_closed: flags.getattr("message_closed")?.is_truthy()?,
        approval_pending: flags.getattr("approval_pending")?.is_truthy()?,
        terminal_tool_completed: flags.getattr("terminal_tool_completed")?.is_truthy()?,
        terminal_nudge_used: flags.getattr("terminal_nudge_used")?.is_truthy()?,
    })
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
            Some(tool_calls_of(&calls)?)
        },
    })
}

fn write_flags(before: &TurnFlags, now: &TurnFlags, target: &Bound<'_, PyAny>) -> PyResult<()> {
    if before.assistant_message_idx != now.assistant_message_idx {
        target.setattr("assistant_message_idx", now.assistant_message_idx)?;
    }
    for (name, was, is) in [
        (
            "terminal_yielded",
            before.terminal_yielded,
            now.terminal_yielded,
        ),
        ("backstop_armed", before.backstop_armed, now.backstop_armed),
        (
            "message_closed",
            before.message_closed,
            now.message_closed,
        ),
        (
            "approval_pending",
            before.approval_pending,
            now.approval_pending,
        ),
        (
            "terminal_tool_completed",
            before.terminal_tool_completed,
            now.terminal_tool_completed,
        ),
        (
            "terminal_nudge_used",
            before.terminal_nudge_used,
            now.terminal_nudge_used,
        ),
    ] {
        if was != is {
            target.setattr(name, is)?;
        }
    }
    Ok(())
}

fn write_outcome(
    before: &TurnPolicyOutcome,
    now: &TurnPolicyOutcome,
    target: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = target.py();
    if before.directive != now.directive {
        target.setattr(
            "directive",
            enum_to_host(
                py,
                &format!("{CONTRACT}.TurnDirective"),
                now.directive.as_str(),
            )?,
        )?;
    }
    if before.extra_turn != now.extra_turn {
        target.setattr("extra_turn", now.extra_turn)?;
    }
    if before.turn_budget != now.turn_budget {
        target.setattr("turn_budget", now.turn_budget)?;
    }
    if before.rebuild_context != now.rebuild_context {
        target.setattr("rebuild_context", now.rebuild_context)?;
    }
    if before.reason != now.reason {
        target.setattr("reason", &now.reason)?;
    }
    if before.tool_calls != now.tool_calls {
        match &now.tool_calls {
            Some(calls) => {
                let list = PyList::empty(py);
                for call in calls {
                    list.append(model_to_host(py, TOOL_CALL, call)?)?;
                }
                target.setattr("tool_calls", list)?;
            }
            None => target.setattr("tool_calls", py.None())?,
        }
    }
    Ok(())
}

/// The failure a policy stored on the turn (`turn.stored_stream_error =
/// (exc, kind)`), kept for the host's object.
pub(crate) type Stored = Arc<LevelLock<Option<(PortError, String)>>>;

/// The host's turn and what was last written to it.
#[derive(Clone)]
struct HostTurn {
    turn: Arc<Py<PyAny>>,
    written: Arc<LevelLock<Option<Written>>>,
    stored: Stored,
}

impl HostTurn {
    /// Write what the policy changed since the last write.
    fn sync(&self, cx: &CallCx, native: &TurnContext) -> Result<(), PortError> {
        let stored = self.stored.with(|s| s.clone());
        let now = Written {
            flags: native.flags.snapshot(),
            outcome: native.outcome.snapshot(),
            stored: stored
                .as_ref()
                .map(|(e, k)| (e.raised().message().to_owned(), k.clone())),
        };
        let Some(before) = self.written.with(|w| w.clone()) else {
            return Ok(());
        };
        if before == now && stored.is_none() {
            return Ok(());
        }
        let store = stored.filter(|_| before.stored != now.stored);
        self.written.with(|w| *w = Some(now.clone()));
        on_host(cx, &self.turn, move |turn| {
            write_flags(&before.flags, &now.flags, &turn.getattr("flags")?)?;
            write_outcome(&before.outcome, &now.outcome, &turn.getattr("outcome")?)?;
            if let Some((error, kind)) = store {
                let py = turn.py();
                let raised = port_error_into_py(py, &error).into_value(py);
                turn.setattr(
                    "stored_stream_error",
                    PyTuple::new(
                        py,
                        [
                            raised.into_any(),
                            kind.into_pyobject(py)?.into_any().unbind(),
                        ],
                    )?,
                )?;
            }
            Ok(())
        })
    }
}

/// The sink that writes the turn back before each event.
struct WritebackSink<'a> {
    cx: &'a CallCx,
    host: HostTurn,
    native: &'a TurnContext,
    out: &'a mut dyn EventSink,
    failed: Option<PortError>,
}

impl EventSink for WritebackSink<'_> {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        Box::pin(async move {
            if let Err(error) = self.host.sync(self.cx, self.native) {
                self.failed = Some(error);
                return Err(Closed);
            }
            self.out.emit(event).await
        })
    }
}

/// The host's checkpoint, then what it set on the host's flags put back into
/// the policy's own: a checkpoint the host built over the flags it was handed
/// (`_cancel_checkpoint(engine, flags, policies)` sets `terminal_yielded` on
/// them) is read by the policy through its cell.
struct FlagsBack {
    inner: Box<dyn protocore::ports::drive::PortStream<TurnEvent>>,
    turn: Arc<Py<PyAny>>,
    cell: TurnFlagsCell,
    seen: TurnFlags,
}

impl FlagsBack {
    fn merge(&self) -> Result<(), PortError> {
        crate::rt::gil::py_enter(|py| -> PyResult<()> {
            let now = flags_from_host(&self.turn.bind(py).getattr("flags")?)?;
            self.cell.with(|flags| {
                macro_rules! take {
                    ($($f:ident),*) => {$(if now.$f != self.seen.$f { flags.$f = now.$f; })*};
                }
                take!(
                    terminal_yielded,
                    backstop_armed,
                    message_closed,
                    approval_pending,
                    terminal_tool_completed,
                    terminal_nudge_used
                );
            });
            Ok(())
        })
        .map_err(|e| crate::rt::gil::py_enter(|py| port_error_from_py(py, e)))
    }
}

impl protocore::ports::drive::PortStream<TurnEvent> for FlagsBack {
    fn next<'a>(
        &'a mut self,
        cx: &CallCx,
    ) -> protocore::ports::PortFuture<'a, Option<TurnEvent>> {
        let cx = cx.fork();
        protocore::ports::native(async move {
            let item = self.inner.next(&cx).await?;
            if item.is_none() {
                self.merge()?;
            }
            Ok(item)
        })
    }

    fn aclose<'a>(&'a mut self, cx: &CallCx) -> protocore::ports::PortFuture<'a, ()> {
        self.inner.aclose(cx)
    }
}

/// Whether `value` is the function the facade's `TurnContext` defaults a
/// callback field to.
fn is_default(value: &Bound<'_, PyAny>, default: &str) -> PyResult<bool> {
    let module = value.py().import(CONTRACT)?;
    Ok(match module.getattr(default) {
        Ok(found) => value.is(&found),
        Err(_) => false,
    })
}

/// The facade's `turn` as the crate's, its engine the host's object.
fn read_turn(
    turn: &Bound<'_, PyAny>,
    ctx: &HostCtx,
    native_engine: Option<&protocore::runtime::query_engine::QueryEngine>,
) -> PyResult<(TurnContext, Written)> {
    let engine = turn.getattr("engine")?;
    // The run a native engine object stands for is read natively; any other
    // object member by member.
    let state: Arc<dyn protocore::ports::policy::TurnState> = match native_engine {
        Some(native) => native.turn_state(),
        None => Arc::new(HostEngine(Arc::new(engine.unbind()))),
    };
    let coordinate: TurnCoordinate = enum_value(&turn.getattr("coordinate")?)?
        .parse()
        .map_err(pyo3::exceptions::PyValueError::new_err)?;
    let flags = flags_from_host(&turn.getattr("flags")?)?;
    let outcome = outcome_from_host(&turn.getattr("outcome")?)?;
    let mut native = TurnContext::new(state, TurnFlagsCell::new(flags.clone()), coordinate);
    native.outcome = TurnOutcomeCell::new(outcome.clone());
    native.text_emitted = turn.getattr("text_emitted")?.is_truthy()?;
    native.reasoning_emitted = turn.getattr("reasoning_emitted")?.is_truthy()?;
    native.terminal_tool_finished = turn.getattr("terminal_tool_finished")?.is_truthy()?;
    native.turn_budget = turn.getattr("turn_budget")?.extract()?;
    let py = turn.py();
    let stored = turn.getattr("stored_stream_error")?;
    let mut written_stored = None;
    if !stored.is_none() {
        let (error, kind): (Bound<'_, PyAny>, String) = stored.extract()?;
        let error = port_error_from_py(py, PyErr::from_value(error));
        written_stored = Some((error.raised().message().to_owned(), kind.clone()));
        native.stored_stream_error = Some((error, kind));
    }
    native.tool_calls_pending = turn.getattr("tool_calls_pending")?.is_truthy()?;
    native.pending_tool_calls = tool_calls_of(&turn.getattr("pending_tool_calls")?)?;
    native.finish_reason = turn.getattr("finish_reason")?.extract()?;
    native.stream_cut_reason = turn.getattr("stream_cut_reason")?.extract()?;
    let stream_error = turn.getattr("stream_error")?;
    if !stream_error.is_none() {
        native.stream_error = Some(port_error_from_py(py, PyErr::from_value(stream_error)));
    }
    native.reasoning_chars = turn.getattr("reasoning_chars")?.extract()?;
    native.tool_results_ready = turn.getattr("tool_results_ready")?.is_truthy()?;
    native.dispatched_tools = turn.getattr("dispatched_tools")?.is_truthy()?;
    // The turn's callbacks, called when the policy calls them; one left at
    // the facade's default does what the default does.
    let record = turn.getattr("record_partial_attempt")?;
    if !is_default(&record, "_do_nothing")? {
        let record = HostFn::new(&record);
        native.record_partial_attempt =
            Some(Arc::new(move || record.call_value::<()>(None, Args::new())));
    }
    let checkpoint = turn.getattr("cancel_checkpoint")?;
    if !is_default(&checkpoint, "_no_events")? {
        let checkpoint = HostFn::new(&checkpoint);
        let host_turn = Arc::new(turn.clone().unbind());
        let cell = native.flags.clone();
        native.cancel_checkpoint = Some(Arc::new(move || {
            let seen = cell.snapshot();
            let stream = checkpoint.call(
                None,
                Args::new(),
                Box::new(|py, value| {
                    HostStream::<TurnEvent>::new(&value, |v, _| {
                        crate::rt::callable::turn_event_from_py(v)
                            .map(crate::compat::stream::Item::Value)
                    })
                    .map_err(|err| port_error_from_py(py, err))
                }),
            )?;
            Ok(Box::new(FlagsBack {
                inner: Box::new(stream),
                turn: host_turn.clone(),
                cell: cell.clone(),
                seen,
            }) as Box<dyn protocore::ports::drive::PortStream<TurnEvent>>)
        }));
    }
    let guard = turn.getattr("stream_repeat_guard")?;
    if !is_default(&guard, "_nothing_repeated")? {
        let guard = HostFn::new(&guard);
        let pending = ctx.clone();
        native.stream_repeat_guard = Some(Arc::new(move || {
            pending.detached_with(
                &guard,
                Args::new(),
                Box::new(|py, value| {
                    if value.is_none() {
                        return Ok(None);
                    }
                    value
                        .extract::<(String, i64)>()
                        .map(Some)
                        .map_err(|err| port_error_from_py(py, err))
                }),
                None,
            )
        }));
    }
    let written = Written {
        flags,
        outcome,
        stored: written_stored,
    };
    Ok((native, written))
}

/// One application, as a drive of its own.
struct Apply {
    native_engine: Option<protocore::runtime::query_engine::QueryEngine>,
    /// The ports of the drive when the turn's engine is not a native one,
    /// made with the GIL when the stream is opened.
    no_engine_ports: Option<Arc<arc_swap::ArcSwap<protocore::ports::Ports>>>,
    policy: Py<PyAny>,
    turn: Arc<Py<PyAny>>,
    build: Option<Build>,
    stored: Stored,
}

fn failure(stop: PolicyStop) -> TurnFailure {
    match stop {
        PolicyStop::Closed => TurnFailure::Closed,
        PolicyStop::Port(err) => TurnFailure::Port(err),
    }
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
            native_engine,
            no_engine_ports,
            policy,
            turn,
            build,
            stored,
        } = *self;
        Box::pin(async move {
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = match (&native_engine, no_engine_ports) {
                (Some(engine), _) => engine.call_cx(scope, drive.id()),
                (None, ports) => CallCx::new(
                    scope,
                    ports.expect("the ports of a drive over no native engine"),
                    drive.id(),
                    String::new(),
                    String::new(),
                ),
            };
            let build = build.expect("an application runs once");
            let turn_obj = turn.clone();
            let native_engine = native_engine.clone();
            let built = on_host(&cx, &turn_obj, move |turn| {
                let py = turn.py();
                let ctx = HostCtx::new(turn.getattr("engine")?.unbind());
                let (native, written) = read_turn(turn, &ctx, native_engine.as_ref())?;
                let made = build(policy.bind(py), &ctx, &native)?;
                Ok((ctx, native, written, made))
            });
            let (ctx, native, written, made) = built.map_err(TurnFailure::Port)?;
            let host = HostTurn {
                turn,
                written: Arc::new(LevelLock::new(Level::Cell, Some(written))),
                stored,
            };
            let mut drive_sink = DriveSink::new(&cx);
            let mut origins = ctx.sink(&cx, &mut drive_sink);
            let mut sink = WritebackSink {
                cx: &cx,
                host: host.clone(),
                native: &native,
                out: &mut origins,
                failed: None,
            };
            let ran = made.apply(&cx, &native, &mut sink).await;
            if let Some(error) = sink.failed.take() {
                return Err(TurnFailure::Port(error));
            }
            if let Err(PolicyStop::Closed) = ran {
                return Err(TurnFailure::Closed);
            }
            let wrote = host.sync(&cx, &native);
            ran.map_err(failure)?;
            wrote.map_err(TurnFailure::Port)?;
            ctx.take_pending().map_err(TurnFailure::Port)?;
            Ok(None)
        })
    }
}

/// `policy.apply(turn)` as the reference's async generator.
pub(crate) fn apply(
    policy: &Bound<'_, PyAny>,
    turn: &Bound<'_, PyAny>,
    build: Build,
    stored: Stored,
) -> PyResult<Py<PyAny>> {
    let py = turn.py();
    let native_engine = crate::engine::view::native_engine(&turn.getattr("engine")?).ok();
    let no_engine_ports = native_engine
        .is_none()
        .then(|| crate::rt::callable::no_ports(py));
    let stream = Py::new(
        py,
        TurnStream::new(Box::new(Apply {
            native_engine,
            no_engine_ports,
            policy: policy.clone().unbind(),
            turn: Arc::new(turn.clone().unbind()),
            build: Some(build),
            stored,
        })),
    )?;
    Ok(super::loop_strategies::plan_events(py)?
        .call1((stream,))?
        .unbind())
}

/// A fresh slot for the failure a policy stores on the turn.
pub(crate) fn stored_slot() -> Stored {
    Arc::new(LevelLock::new(Level::Cell, None))
}

/// Work over the host's run, as a drive of its own.
pub(crate) type Work = Box<
    dyn for<'a> FnOnce(
            &'a CallCx,
            &'a dyn protocore::ports::policy::TurnState,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, protocore::runtime::turn_policies::PolicyResult>
        + Send,
>;

struct Events {
    ctx: HostCtx,
    engine: HostEngine,
    /// The ports of a drive over no engine, made with the GIL when the
    /// stream is opened: the drive is polled where the runtime says.
    ports: Arc<arc_swap::ArcSwap<protocore::ports::Ports>>,
    work: Option<Work>,
}

impl TurnBody for Events {
    fn events(&self) -> EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let Events {
            ctx,
            engine,
            ports,
            work,
        } = *self;
        Box::pin(async move {
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = CallCx::new(scope, ports, drive.id(), String::new(), String::new());
            let work = work.expect("the work runs once");
            let mut drive_sink = DriveSink::new(&cx);
            let mut sink = ctx.sink(&cx, &mut drive_sink);
            let ran = work(&cx, &engine, &mut sink).await;
            ran.map_err(failure)?;
            ctx.take_pending().map_err(TurnFailure::Port)?;
            Ok(None)
        })
    }
}

/// An async generator of the events `make(ctx)`'s work yields over the
/// host's `engine`; `make` runs now, with the GIL held.
pub(crate) fn run_events(
    engine: &Bound<'_, PyAny>,
    make: Box<dyn FnOnce(Python<'_>, HostCtx) -> Work + '_>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let ctx = HostCtx::new(engine.clone().unbind());
    let work = make(py, ctx.clone());
    let stream = Py::new(
        py,
        TurnStream::new(Box::new(Events {
            engine: HostEngine(Arc::new(engine.clone().unbind())),
            ctx,
            ports: crate::rt::callable::no_ports(py),
            work: Some(work),
        })),
    )?;
    Ok(super::loop_strategies::plan_events(py)?
        .call1((stream,))?
        .unbind())
}
