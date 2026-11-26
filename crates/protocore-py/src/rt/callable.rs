// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A callable of the host as the crate's `Arc<dyn Fn>`, and the async
//! generators of either side as the other's.
//!
//! The reference hands its policies and strategies plain callables
//! (`Callable[[Any], T]`, `Callable[[Any], AsyncIterator[TurnEvent]]`), and
//! the crate takes them as `Arc<dyn Fn>` primitives (`RunFn`, `EventSource`,
//! ...). [`HostFn`] is one Python callable as native code calls it:
//!
//! * from a worker of the runtime the call is a request of the drive the
//!   code runs for - the consuming task makes it on the loop's thread (the
//!   trampoline) and the worker waits without the GIL
//!   ([`DriveShared::inline_blocking`] for a sync call,
//!   [`DriveShared::inline`] for an awaited one). The drive is the one of
//!   the `CallCx` the primitive gets, or, for a primitive that gets none,
//!   the drive whose turn is running on this task ([`current_drive`]);
//! * while the consumer polls the turn on the loop's thread, the call is
//!   made right in that poll, in the consumer's task;
//! * a callable marked `protocore.native.thread_safe(f)` is called on the
//!   thread that polls the turn instead (a worker, or the loop's thread),
//!   in a copy of the consumer's context, as the port adapters call such an
//!   object;
//! * a thread of the host calling native code itself (the GIL held or
//!   free) makes the call right there.
//!
//! A sync call takes what the callable returned as its value, awaitable or
//! not, as `f(x)` does in the reference; [`HostFn::call_async`] awaits it
//! when it is awaitable, as `await f(x)` does.
//!
//! The generators:
//!
//! * [`event_source`]: a host callable that returns an async iterator of
//!   events is the crate's [`EventSource`]: the iterator is driven one
//!   `__anext__` at a time in the consumer's task (no prefetch), every event
//!   goes to the sink as it arrives, and a sink that is closed closes the
//!   iterator (`aclose`) - `async for e in f(run): yield e`. An event the
//!   sink hands to the drive untouched reaches the consumer as the very
//!   object the host yielded;
//! * [`native_events`]: a native body that emits into an [`EventSink`] is a
//!   Python async iterator (a [`TurnStream`]; the facade wraps it with
//!   `protocore.native.run_generator`), lockstep like the turn itself.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::TurnEvent;
use protocore::ports::drive::CallCx;
use protocore::ports::policy::TurnState;
use protocore::ports::{PortError, PortFuture, Ports, ready};
use protocore::runtime::turn_policies::{
    DriveSink, EventSink, EventSource, MaybeStrFn, PolicyResult, PolicyStop, RunFn,
    StateChangeEmitter, await_port,
};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyTuple};

use super::counters::SYNC_DIRECT_CALLS;
use super::drive::{
    Drive, DriveResult, DriveShared, EventToPy, TurnBody, TurnFailure, current_drive,
};
use super::gil::py_try_enter;
use super::host_error::{HostError, port_error_from_py};
use super::runtime::on_runtime_thread;
use super::turn_stream::TurnStream;
use super::turn_task::in_turn_poll;
use crate::compat::convert::{Args, FromHost, ToHost};
use crate::compat::host::{drive_of, is_thread_safe};
use crate::compat::stream::{HostStream, Item};
use protocore::ports::drive::PortStream;

/// How the value a host call returned becomes the native one (on the loop's
/// thread, or wherever the call was made).
pub(crate) type Convert<T> =
    Box<dyn FnOnce(Python<'_>, Bound<'_, PyAny>) -> Result<T, PortError> + Send + 'static>;

/// The value converted by its [`FromHost`].
pub(crate) fn from_host<T: FromHost>() -> Convert<T> {
    Box::new(|py, value| T::from_host(&value).map_err(|err| port_error_from_py(py, err)))
}

/// One Python callable of the host, as native code calls it.
#[derive(Clone)]
pub(crate) struct HostFn {
    obj: Arc<Py<PyAny>>,
    thread_safe: bool,
}

const RUNTIME_ERROR: [&str; 3] = [
    "builtins.RuntimeError",
    "builtins.Exception",
    "builtins.BaseException",
];

fn no_drive(what: &str) -> PortError {
    PortError::exception(
        RUNTIME_ERROR,
        format!("a host callable is {what} on the runtime only in a drive of the binding"),
    )
}

impl HostFn {
    /// Wrap `obj`; whether it is `thread_safe` is read now.
    pub(crate) fn new(obj: &Bound<'_, PyAny>) -> Self {
        Self {
            obj: Arc::new(obj.clone().unbind()),
            thread_safe: is_thread_safe(obj),
        }
    }

    fn make(&self, args: Args) -> impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static {
        let obj = self.obj.clone();
        move |py| {
            let (pos, kw) = args.build(py)?;
            Ok(obj.bind(py).call(pos, kw.as_ref())?.unbind())
        }
    }

    /// `f(*args)`: a sync call; what it returned is the value, awaitable or
    /// not. On a worker it waits for the consuming task without the GIL.
    pub(crate) fn call<T: Send + 'static>(
        &self,
        cx: Option<&CallCx>,
        args: Args,
        convert: Convert<T>,
    ) -> Result<T, PortError> {
        let make = self.make(args);
        // The turn is polled on a worker, or by its consumer on the loop's
        // thread: a call of the turn either way, made as a call of the
        // compat lane's objects is (`compat::host`). Any other thread is a
        // host thread calling native code itself.
        if !on_runtime_thread() && !in_turn_poll() {
            SYNC_DIRECT_CALLS.bump();
            let drive = cx
                .and_then(|cx| drive_of(cx).map(DriveShared::me))
                .or_else(current_drive);
            return py_try_enter(|py| {
                if let Some(drive) = &drive {
                    drive.before_host(py);
                }
                let made = make(py);
                if let Some(drive) = &drive {
                    drive.after_host(py);
                }
                match made {
                    Ok(value) => convert(py, value.into_bound(py)),
                    Err(err) => Err(port_error_from_py(py, err)),
                }
            })
            .map_err(HostError::into_port)?;
        }
        let held;
        let drive: &DriveShared = match cx.and_then(drive_of) {
            Some(drive) => drive,
            None => {
                held = current_drive().ok_or_else(|| no_drive("called"))?;
                &held
            }
        };
        // On the thread that polls the turn, in a copy of the consumer's
        // context.
        if self.thread_safe {
            return call_direct(drive, make, convert);
        }
        // In the consuming task: through its queue from a worker, right in
        // the poll on the loop's thread. The trampoline awaits an awaitable
        // a call returns; a sync call of the reference does not, so the
        // value travels in a 1-tuple.
        drive.inline_blocking(
            move |py| {
                let value = make(py)?;
                Ok(PyTuple::new(py, [value])?.into_any().unbind())
            },
            move |py, boxed| {
                let value = boxed
                    .get_item(0)
                    .map_err(|err| port_error_from_py(py, err))?;
                convert(py, value)
            },
        )
    }

    /// [`Self::call`] with the value read by its [`FromHost`].
    pub(crate) fn call_value<T: FromHost>(
        &self,
        cx: Option<&CallCx>,
        args: Args,
    ) -> Result<T, PortError> {
        self.call(cx, args, from_host::<T>())
    }

    /// `await f(*args)` where the reference awaits what the callable
    /// returns when it is awaitable: in the consuming task (the trampoline),
    /// interruptible like any host call of the turn.
    pub(crate) fn call_async<T: Send + 'static>(
        &self,
        cx: Option<&CallCx>,
        args: Args,
        convert: Convert<T>,
    ) -> PortFuture<'static, T> {
        let drive = match cx.and_then(drive_of) {
            Some(drive) => drive.handle(),
            None => match current_drive() {
                Some(drive) => drive,
                None => return ready(Err(no_drive("awaited"))),
            },
        };
        Box::pin(drive.inline(self.make(args), convert))
    }
}

/// A sync call of a `thread_safe` callable on the thread that polls the turn
/// (a worker, or the loop's thread when the consumer polls), in a copy of
/// the consumer's context.
fn call_direct<T: Send + 'static>(
    drive: &DriveShared,
    make: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static,
    convert: Convert<T>,
) -> Result<T, PortError> {
    let context = drive.consumer_context()?;
    SYNC_DIRECT_CALLS.bump();
    py_try_enter(move |py| {
        drive.before_host(py);
        let run = || -> PyResult<Py<PyAny>> {
            // A copy per call: two branches calling at once would otherwise
            // enter one context from two threads.
            let copy = super::drive::CopyContext::copy(&*context, py)?;
            let cell = LevelLock::new(Level::Cell, Some(make));
            let thunk = PyCFunction::new_closure(
                py,
                None,
                None,
                move |args: &Bound<'_, PyTuple>, _kw: Option<&Bound<'_, PyDict>>| {
                    let make = cell
                        .with(Option::take)
                        .ok_or_else(|| PyRuntimeError::new_err("called twice"))?;
                    make(args.py())
                },
            )?;
            Ok(copy.call_method1("run", (thunk,))?.unbind())
        };
        let made = run();
        drive.after_host(py);
        match made {
            Ok(value) => convert(py, value.into_bound(py)),
            Err(err) => Err(port_error_from_py(py, err)),
        }
    })
    .map_err(HostError::into_port)?
}

// ------------------------------------------------------------ the primitives

/// The run a primitive of the reference is called with: the object the host
/// handed the facade (`engine`), passed as it is.
#[derive(Clone)]
pub(crate) struct HostRun(pub(crate) Arc<Py<PyAny>>);

impl ToHost for HostRun {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.0.clone_ref(py))
    }
}

/// `Callable[[Any], T]` as a [`RunFn`]: `f(run)`.
pub(crate) fn run_fn<T: FromHost>(f: HostFn, run: HostRun) -> RunFn<T> {
    Arc::new(move |cx: &CallCx, _state: &dyn TurnState| {
        f.call_value::<T>(Some(cx), Args::new().pos(run.clone()))
    })
}

/// `Callable[[Any, str | None], T]` as a [`MaybeStrFn`]: `f(run, value)`.
pub(crate) fn maybe_str_fn<T: FromHost>(f: HostFn, run: HostRun) -> MaybeStrFn<T> {
    Arc::new(
        move |cx: &CallCx, _state: &dyn TurnState, value: Option<&str>| {
            f.call_value::<T>(
                Some(cx),
                Args::new().pos(run.clone()).pos(value.map(str::to_owned)),
            )
        },
    )
}

/// `Callable[[Any, str], TurnEvent]` as a [`StateChangeEmitter`]:
/// `f(run, reason)`.
pub(crate) fn state_change_emitter(f: HostFn, run: HostRun) -> StateChangeEmitter {
    Arc::new(move |cx: &CallCx, _state: &dyn TurnState, reason: &str| {
        f.call(
            Some(cx),
            Args::new().pos(run.clone()).pos(reason.to_owned()),
            Box::new(|py, value| {
                let origin =
                    HostEvent::from_host(&value).map_err(|err| port_error_from_py(py, err))?;
                Ok(origin.event)
            }),
        )
    })
}

/// A callable that takes nothing: `f()`, the drive found by the task.
pub(crate) fn nullary<T: FromHost>(
    f: HostFn,
) -> Arc<dyn Fn() -> Result<T, PortError> + Send + Sync> {
    Arc::new(move || f.call_value::<T>(None, Args::new()))
}

// ------------------------------------------------------------- the events

/// An event the host made, with the object it came as.
pub(crate) struct HostEvent {
    pub(crate) event: TurnEvent,
    pub(crate) object: Py<PyAny>,
}

/// The facade's `TurnEvent` (or a subclass, or anything with its fields)
/// as the crate's: the native value when the object is the native class,
/// its `model_dump()` otherwise.
pub(crate) fn turn_event_from_py(value: &Bound<'_, PyAny>) -> PyResult<TurnEvent> {
    let document =
        match crate::types::model::native_read(value, crate::types::model::NativePart::Document) {
            Some(document) => document?,
            None => {
                let kwargs = PyDict::new(value.py());
                kwargs.set_item("mode", "json")?;
                let dumped = value.call_method("model_dump", (), Some(&kwargs))?;
                crate::types::pydantic::depythonize(&dumped)
                    .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?
            }
        };
    crate::types::pydantic::read_value(document)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}

impl FromHost for HostEvent {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(HostEvent {
            event: turn_event_from_py(value)?,
            object: value.clone().unbind(),
        })
    }
}

fn read_event(value: &Bound<'_, PyAny>, _first: bool) -> PyResult<Item<HostEvent>> {
    HostEvent::from_host(value).map(Item::Value)
}

/// `Callable[[Any], AsyncIterator[TurnEvent]]` as an [`EventSource`]:
/// `async for event in f(run): yield event`.
///
/// `f(run)` is a sync call (it returns the iterator); every `__anext__` is
/// a call of the consuming task, made when the sink took the previous event
/// (no prefetch). A sink that is closed closes the iterator (`aclose`) and
/// the source stops with [`PolicyStop::Closed`]; an iterator that raised is
/// finished and is not closed (`turn_policies::pump`).
pub(crate) fn event_source(f: HostFn, run: HostRun) -> EventSource {
    protocore::runtime::turn_policies::event_source(
        move |cx: &CallCx, _state: &dyn TurnState, out: &mut dyn EventSink| {
            let f = f.clone();
            let run = run.clone();
            Box::pin(async move {
                let it = f.call(
                    Some(cx),
                    Args::new().pos(run),
                    Box::new(|py, value| {
                        HostStream::new(&value, read_event)
                            .map_err(|err| port_error_from_py(py, err))
                    }),
                )?;
                pump_host(cx, it, out).await
            }) as BoxFuture<'_, PolicyResult>
        },
    )
}

/// `async for event in stream: yield event`, the host's object handed on.
pub(crate) async fn pump_host(
    cx: &CallCx,
    mut stream: HostStream<HostEvent>,
    out: &mut dyn EventSink,
) -> PolicyResult {
    let drive = drive_of(cx);
    loop {
        let Some(item) = await_port(cx, stream.next(cx)).await? else {
            return Ok(());
        };
        if let Some(drive) = drive {
            drive.remember_origin(&item.event, item.object);
        }
        let id = item.event.id.clone();
        let emitted = out.emit(item.event).await;
        if let Some(drive) = drive {
            drive.forget_origin(&id);
        }
        if emitted.is_err() {
            await_port(cx, stream.aclose(cx)).await?;
            return Err(PolicyStop::Closed);
        }
    }
}

// ---------------------------------------------------- native -> host stream

/// A native body that emits into a sink, as a drive's turn.
pub(crate) type SinkBody = Box<
    dyn for<'a> FnOnce(&'a CallCx, &'a mut dyn EventSink) -> BoxFuture<'a, PolicyResult> + Send,
>;

struct SinkTurn {
    body: Option<SinkBody>,
    ports: Arc<arc_swap::ArcSwap<Ports>>,
    run_id: String,
    tenant_id: String,
    events: EventToPy,
}

impl TurnBody for SinkTurn {
    fn events(&self) -> EventToPy {
        self.events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let SinkTurn {
            body,
            ports,
            run_id,
            tenant_id,
            ..
        } = *self;
        Box::pin(async move {
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = CallCx::new(scope, ports, drive.id(), run_id, tenant_id);
            let body = body.expect("a sink turn runs once");
            let mut sink = DriveSink::new(&cx);
            match body(&cx, &mut sink).await {
                Ok(()) => Ok(None),
                Err(PolicyStop::Closed) => Err(TurnFailure::Closed),
                Err(PolicyStop::Port(err)) => Err(TurnFailure::Port(err)),
            }
        })
    }
}

/// Ports over no host objects: the context of a native body that calls no
/// port but the primitives it is given.
pub(crate) fn no_ports(py: Python<'_>) -> Arc<arc_swap::ArcSwap<Ports>> {
    use crate::compat::detect;
    let none = py.None().into_bound(py);
    Arc::new(arc_swap::ArcSwap::from_pointee(Ports::new(
        detect::llm_provider(&none),
        detect::tool_registry(&none),
        detect::event_stream(&none),
        detect::hook_manager(&none),
        detect::skill_store(&none),
        detect::blob_store(&none),
    )))
}

/// A native body that emits events as a Python async iterator (a
/// [`TurnStream`]: `next()` / `close()`; the facade's
/// `protocore.native.run_generator` makes it an async generator). Nothing
/// runs until the first `next()`; the body's calls into the host run in the
/// task that iterates.
pub(crate) fn native_events(
    py: Python<'_>,
    ports: Arc<arc_swap::ArcSwap<Ports>>,
    run_id: impl Into<String>,
    tenant_id: impl Into<String>,
    body: SinkBody,
) -> PyResult<Py<TurnStream>> {
    Py::new(
        py,
        TurnStream::new(Box::new(SinkTurn {
            body: Some(body),
            ports,
            run_id: run_id.into(),
            tenant_id: tenant_id.into(),
            events: crate::bind::leaves::events::turn_event_to_py,
        })),
    )
}

/// Native bodies over the adapters, for the bridge's tests (feature
/// `rt-testing`).
#[cfg(feature = "rt-testing")]
pub(crate) mod testing {
    use std::sync::atomic::{AtomicI64, Ordering};

    use protocore::ports::contract::{
        LoopState, PendingInterrupt, SharedLoopConstants, TokenUsage,
    };
    use protocore::ports::engine_view::HistorySnapshot;
    use protocore::runtime::events::types::EventType;
    use serde_json::{Map, Value};

    use super::*;
    use crate::compat::convert::Raw;
    use crate::rt::host_awaitable::host_awaitable;
    use crate::rt::turn_next::TurnNext;

    /// A run the adapters never read: the primitives call the host's `run`.
    struct NoState;

    fn unused() -> PortError {
        PortError::exception(RUNTIME_ERROR, "the test's run state is not read")
    }

    impl TurnState for NoState {
        fn history(&self, _: &CallCx) -> Result<HistorySnapshot, PortError> {
            Err(unused())
        }
        fn set_history(&self, _: &CallCx, _: HistorySnapshot) -> Result<(), PortError> {
            Err(unused())
        }
        fn state(&self, _: &CallCx) -> Result<LoopState, PortError> {
            Err(unused())
        }
        fn set_state(&self, _: &CallCx, _: LoopState) -> Result<(), PortError> {
            Err(unused())
        }
        fn compaction_backoff_left(&self, _: &CallCx) -> Result<i64, PortError> {
            Err(unused())
        }
        fn set_compaction_backoff_left(&self, _: &CallCx, _: i64) -> Result<(), PortError> {
            Err(unused())
        }
        fn compaction_backoff_prompt_tokens(&self, _: &CallCx) -> Result<i64, PortError> {
            Err(unused())
        }
        fn set_compaction_backoff_prompt_tokens(
            &self,
            _: &CallCx,
            _: i64,
        ) -> Result<(), PortError> {
            Err(unused())
        }
        fn rc(&self, _: &CallCx) -> Result<SharedLoopConstants, PortError> {
            Err(unused())
        }
        fn stop_requested(&self, _: &CallCx) -> Result<bool, PortError> {
            Err(unused())
        }
        fn is_terminal(&self, _: &CallCx) -> Result<bool, PortError> {
            Err(unused())
        }
        fn total_usage(&self, _: &CallCx) -> Result<TokenUsage, PortError> {
            Err(unused())
        }
        fn transition_to(&self, _: &CallCx, _: LoopState) -> Result<(), PortError> {
            Err(unused())
        }
        fn turn_id(&self, _: &CallCx) -> Result<String, PortError> {
            Err(unused())
        }
        fn prompt_text(
            &self,
            _: &CallCx,
            _: &str,
            _: Map<String, Value>,
        ) -> Result<String, PortError> {
            Err(unused())
        }
        fn persist_snapshot<'a>(&'a self, _: &CallCx) -> PortFuture<'a, ()> {
            ready(Err(unused()))
        }
        fn mark_pending_approval(
            &self,
            _: &CallCx,
            _: &str,
            _: &str,
            _: Option<Map<String, Value>>,
        ) -> Result<PendingInterrupt, PortError> {
            Err(unused())
        }
        fn needs_compaction(&self, _: &CallCx) -> Result<bool, PortError> {
            Err(unused())
        }
        fn needs_emergency_compaction(&self, _: &CallCx) -> Result<bool, PortError> {
            Err(unused())
        }
        fn forget_tool_name(&self, _: &CallCx, _: &str) -> Result<(), PortError> {
            Err(unused())
        }
        fn release_interrupt(&self, _: &CallCx, _: &str) -> Result<(), PortError> {
            Err(unused())
        }
    }

    /// What a test body does with its context.
    type Work = Box<dyn FnOnce(CallCx) -> BoxFuture<'static, Result<Py<PyAny>, PortError>> + Send>;

    /// A body that runs `work` with a context on its drive and ends with its
    /// value.
    struct Call {
        work: Option<Work>,
        ports: Arc<arc_swap::ArcSwap<Ports>>,
    }

    impl TurnBody for Call {
        fn events(&self) -> EventToPy {
            crate::bind::leaves::events::turn_event_to_py
        }

        fn is_turn(&self) -> bool {
            false
        }

        fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
            let Call { work, ports } = *self;
            Box::pin(async move {
                let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
                let cx = CallCx::new(scope, ports, drive.id(), "", "");
                let work = work.expect("runs once");
                match work(cx).await {
                    Ok(value) => Ok(Some(Box::new(value) as Box<dyn crate::rt::drive::IntoPy>)),
                    Err(err) => Err(TurnFailure::Port(err)),
                }
            })
        }
    }

    fn awaitable(py: Python<'_>, work: Work) -> PyResult<Py<TurnNext>> {
        host_awaitable(
            py,
            Box::new(Call {
                work: Some(work),
                ports: no_ports(py),
            }),
        )
    }

    /// `await _bridge_call(f, run, how)`: native code on a worker calls `f`
    /// through the adapter - `how` is `"run_fn"` (`f(run)` as a `RunFn`),
    /// `"maybe_str"` (`f(run, None)` then `f(run, "x")`, the two values as a
    /// tuple), `"await"` (`await f(run)`), `"nullary"` (`f()`, the drive
    /// found by the task) - and the value is what came back.
    #[pyfunction]
    pub(crate) fn _bridge_call(
        py: Python<'_>,
        f: &Bound<'_, PyAny>,
        run: &Bound<'_, PyAny>,
        how: &str,
    ) -> PyResult<Py<TurnNext>> {
        let f = HostFn::new(f);
        let run = HostRun(Arc::new(run.clone().unbind()));
        let how = how.to_owned();
        awaitable(
            py,
            Box::new(move |cx: CallCx| {
                Box::pin(async move {
                    let value: Raw = match how.as_str() {
                        "run_fn" => run_fn::<Raw>(f, run)(&cx, &NoState)?,
                        "maybe_str" => {
                            let g = maybe_str_fn::<Raw>(f, run);
                            let a = g(&cx, &NoState, None)?;
                            let b = g(&cx, &NoState, Some("x"))?;
                            return py_try_enter(|py| {
                                Ok(PyTuple::new(py, [a.0, b.0])
                                    .map_err(|e| port_error_from_py(py, e))?
                                    .into_any()
                                    .unbind())
                            })
                            .map_err(HostError::into_port)?;
                        }
                        "await" => {
                            f.call_async(Some(&cx), Args::new().pos(run), from_host::<Raw>())
                                .await?
                        }
                        "nullary" => nullary::<Raw>(f)()?,
                        "emitter" => {
                            let event = state_change_emitter(f, run)(&cx, &NoState, "why")?;
                            return py_try_enter(|py| {
                                crate::bind::leaves::events::turn_event_to_py(py, event)
                                    .map_err(|e| port_error_from_py(py, e))
                            })
                            .map_err(HostError::into_port)?;
                        }
                        other => {
                            return Err(PortError::exception(
                                RUNTIME_ERROR,
                                format!("unknown way to call: {other}"),
                            ));
                        }
                    };
                    Ok(value.0)
                })
            }),
        )
    }

    /// `_bridge_call_here(f, arg)`: the adapter called on this thread of the
    /// host, off the runtime: `f(arg)` right here.
    #[pyfunction]
    pub(crate) fn _bridge_call_here(
        py: Python<'_>,
        f: &Bound<'_, PyAny>,
        arg: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let f = HostFn::new(f);
        let arg = Raw(arg.clone().unbind());
        py.detach(|| f.call_value::<Raw>(None, Args::new().pos(arg)))
            .map(|raw| raw.0)
            .map_err(|err| crate::rt::host_error::port_error_into_py(py, &err))
    }

    /// `_bridge_event_source(f, run)`: the events of the host's async
    /// generator function `f(run)` through the adapter's `EventSource` into
    /// the drive's sink, as a stream (`next()` / `close()`).
    #[pyfunction]
    pub(crate) fn _bridge_event_source(
        py: Python<'_>,
        f: &Bound<'_, PyAny>,
        run: &Bound<'_, PyAny>,
    ) -> PyResult<Py<TurnStream>> {
        let source = event_source(HostFn::new(f), HostRun(Arc::new(run.clone().unbind())));
        native_events(
            py,
            no_ports(py),
            "",
            "",
            Box::new(move |cx, out| Box::pin(async move { source(cx, &NoState, out).await })),
        )
    }

    /// How many events [`_bridge_native_events`] has handed on so far.
    static PROGRESS: AtomicI64 = AtomicI64::new(0);

    #[pyfunction]
    pub(crate) fn _bridge_native_progress() -> i64 {
        PROGRESS.load(Ordering::Acquire)
    }

    /// `_bridge_native_events(n)`: a native body that emits `n` events
    /// (`payload = {"i": i}`) into its sink, as a stream; the progress
    /// counter moves after each emit returns.
    #[pyfunction]
    pub(crate) fn _bridge_native_events(py: Python<'_>, n: i64) -> PyResult<Py<TurnStream>> {
        PROGRESS.store(0, Ordering::Release);
        native_events(
            py,
            no_ports(py),
            "run",
            "",
            Box::new(move |_cx, out| {
                Box::pin(async move {
                    for i in 0..n {
                        let mut payload = Map::new();
                        payload.insert("i".into(), Value::from(i));
                        out.emit(TurnEvent::new(EventType::MessageStart, "run", payload))
                            .await?;
                        PROGRESS.store(i + 1, Ordering::Release);
                    }
                    Ok(())
                })
            }),
        )
    }
}
