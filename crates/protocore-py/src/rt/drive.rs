// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One drive of a native turn: what the turn on a worker asks the task that
//! consumes it for, and how it waits for the answer.
//!
//! The turn never runs Python. Whatever the reference does inline in the
//! body of a turn - an event it yields, a tool, hook, policy or store it
//! awaits, a sync method of a port - the turn puts as a [`Request`] on its
//! drive and wakes the loop; the task that awaits `turn.next()` takes the
//! request in [`super::turn_stream`] and runs it itself, in its own context
//! and as its own `current_task()`. A separate host task is made only where
//! the reference makes one ([`DriveShared::spawn_host`]).
//!
//! [`DriveShared`] is the binding's [`DriveScope`]: `emit` is the lockstep
//! `yield`, `cancel` the drive's one-shot signal, and `host()` is the drive
//! itself, which the adapters of host objects downcast to make their calls
//! through the trampoline.
//!
//! A turn waits for the host with a watchdog: a drive whose loop closed or
//! went away while a request was pending ends that wait with
//! [`HostError::LoopClosed`] after at most [`WATCHDOG`], instead of hanging.

use std::any::Any;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use crossbeam_queue::SegQueue;
use futures::FutureExt;
use futures::future::BoxFuture;
use protocore::exec::cancel::CancelSignal;
use protocore::exec::emitter::Closed;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::TurnEvent;
use protocore::ports::{DriveId, DriveScope, PortError, TurnScope};
use pyo3::prelude::*;
use tokio::sync::oneshot;

use super::counters;
use super::gil::py_try_enter;
use super::host_call::{CallKind, HostCall};
use super::host_error::{HostError, port_error_from_py};
use super::loop_queue::{LoopJob, QueueCore};
use super::runtime::{self, on_runtime_thread};

/// How long a wait for the host goes before it looks whether the host's loop
/// is still there (a constant of the binding, not a runtime constant: it
/// guards the bridge, not the turn).
pub(crate) const WATCHDOG: Duration = Duration::from_millis(500);

/// A value the turn hands to the host, made a Python object on the loop's
/// thread.
pub(crate) trait IntoPy: Send {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>>;
}

impl IntoPy for Py<PyAny> {
    fn into_py(self: Box<Self>, _py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(*self)
    }
}

/// How a drive makes its [`TurnEvent`]s Python objects.
pub(crate) type EventToPy = fn(Python<'_>, TurnEvent) -> PyResult<Py<PyAny>>;

struct EventValue {
    event: TurnEvent,
    convert: EventToPy,
}

impl IntoPy for EventValue {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        (self.convert)(py, self.event)
    }
}

/// Builds a call on the loop's thread: the object it returns is awaited
/// when it is awaitable and taken as the value otherwise.
pub(crate) type MakeCall = Box<dyn FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send>;
/// Takes what the call ended with, on the loop's thread.
pub(crate) type FinishCall = Box<dyn FnOnce(Python<'_>, PyResult<Py<PyAny>>) + Send>;

/// How a drive ended when it did not end with a value.
pub(crate) enum TurnFailure {
    /// A cancellation reached a cancellable await of the turn.
    Cancelled,
    /// The consumer closed the stream (`aclose`, a dropped generator).
    Closed,
    /// A port call failed; the host's exception travels on.
    Port(PortError),
    /// A native error, raised as the Python exception this makes.
    Raise(Box<dyn FnOnce(Python<'_>) -> PyErr + Send>),
    /// The turn panicked.
    Panic(String),
}

impl From<PortError> for TurnFailure {
    fn from(err: PortError) -> Self {
        TurnFailure::Port(err)
    }
}

pub(crate) type DriveResult = Result<Option<Box<dyn IntoPy>>, TurnFailure>;

/// One call into the host in flight.
pub(crate) struct CallCtl {
    pub(crate) id: u64,
    /// The turn gave up on the call: the host's code gets a cancellation.
    pub(crate) cancel_requested: AtomicBool,
    /// The host task of a separate call, once made.
    pub(crate) task: LevelLock<Option<Py<PyAny>>>,
}

static CALL_IDS: AtomicU64 = AtomicU64::new(1);

impl CallCtl {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            id: CALL_IDS.fetch_add(1, Ordering::Relaxed),
            cancel_requested: AtomicBool::new(false),
            task: LevelLock::new(Level::Cell, None),
        })
    }
}

/// What the turn asks the consuming task for.
pub(crate) enum Request {
    /// An event: `true` comes back once the consumer took it and asked for
    /// the next one, `false` when it was refused (closed or cancelled).
    Event {
        event: Box<dyn IntoPy>,
        ack: oneshot::Sender<bool>,
    },
    /// A call the consuming task runs itself.
    Inline {
        make: MakeCall,
        finish: FinishCall,
        ctl: Arc<CallCtl>,
    },
    /// A separate host task, made by the consuming task (so it copies the
    /// consumer's context, as `ensure_future` does).
    Spawn {
        make: MakeCall,
        finish: FinishCall,
        ctl: Arc<CallCtl>,
    },
    /// The turn ended.
    Done(DriveResult),
}

/// What only the loop's thread touches, behind a leaf lock so the drive can
/// be shared with the worker.
#[derive(Default)]
pub(crate) struct LoopSlot {
    /// The future the consuming task waits on while the turn works.
    pub(crate) waiting: Option<Py<PyAny>>,
    /// The call being stepped inline and the future it waits on.
    pub(crate) inline: Option<(u64, Option<Py<PyAny>>)>,
}

/// The drive: the binding's [`DriveScope`].
pub(crate) struct DriveShared {
    me: Weak<DriveShared>,
    id: DriveId,
    pub(crate) queue: Arc<QueueCore>,
    requests: SegQueue<Request>,
    cancel: CancelSignal,
    events: EventToPy,
    /// The consumer closed the stream.
    pub(crate) closed: AtomicBool,
    /// Nobody will consume the stream again.
    pub(crate) orphaned: AtomicBool,
    /// A cancellation reached the native turn: events are refused from now.
    pub(crate) refuse_events: AtomicBool,
    pub(crate) slot: LevelLock<LoopSlot>,
}

/// The turn's handle on its drive.
pub(crate) type Drive = Arc<DriveShared>;

/// A new drive on `queue`, whose events become Python objects by `events`.
pub(crate) fn new_drive(queue: Arc<QueueCore>, events: EventToPy) -> Drive {
    Arc::new_cyclic(|me| DriveShared {
        me: me.clone(),
        id: DriveId::next(),
        queue,
        requests: SegQueue::new(),
        cancel: CancelSignal::new(),
        events,
        closed: AtomicBool::new(false),
        orphaned: AtomicBool::new(false),
        refuse_events: AtomicBool::new(false),
        slot: LevelLock::new(Level::Cell, LoopSlot::default()),
    })
}

impl DriveScope for DriveShared {
    fn emit(&self, ev: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        let value = Box::new(EventValue {
            event: ev,
            convert: self.events,
        });
        Box::pin(self.emit_value(value))
    }

    fn cancel(&self) -> &CancelSignal {
        &self.cancel
    }

    fn host(&self) -> Option<&(dyn Any + Send + Sync)> {
        Some(self)
    }
}

impl DriveShared {
    pub(crate) fn id(&self) -> DriveId {
        self.id
    }

    fn me(&self) -> Drive {
        self.me
            .upgrade()
            .expect("a drive is used only while somebody holds it")
    }

    pub(crate) fn pop(&self) -> Option<Request> {
        self.requests.pop()
    }

    /// Wake the consuming task: resolve the future it waits on.
    pub(crate) fn wake_on_loop(&self, py: Python<'_>) {
        let waiting = self.slot.with(|s| s.waiting.take());
        if let Some(fut) = waiting {
            let fut = fut.bind(py);
            let done = fut
                .call_method0("done")
                .and_then(|d| d.is_truthy())
                .unwrap_or(true);
            if !done && let Err(err) = fut.call_method1("set_result", (py.None(),)) {
                err.write_unraisable(py, Some(fut));
            }
        }
    }

    /// Drop every request not yet taken: whoever waits for one is failed.
    pub(crate) fn drain(&self) {
        while let Some(req) = self.requests.pop() {
            if let Request::Event { ack, .. } = req {
                let _ = ack.send(false);
            }
        }
    }

    fn push(&self, req: Request) {
        self.requests.push(req);
        if self.orphaned.load(Ordering::Acquire) {
            self.drain();
            return;
        }
        self.queue.push(LoopJob::Wake(self.me()));
    }

    /// Why a wait for the host found nobody to answer.
    pub(crate) fn gone(&self) -> HostError {
        if self.queue.loop_gone() {
            HostError::LoopClosed
        } else {
            HostError::Closed
        }
    }

    /// Whether a wait for the host should stop waiting: the consumer is gone
    /// for good, or so is the loop.
    pub(crate) fn abandoned(&self) -> Option<HostError> {
        if self.orphaned.load(Ordering::Acquire) {
            self.drain();
            return Some(HostError::Closed);
        }
        if self.queue.loop_gone() {
            self.drain();
            return Some(HostError::LoopClosed);
        }
        None
    }

    async fn wait_ack(&self, rx: oneshot::Receiver<bool>) -> bool {
        let mut rx = std::pin::pin!(rx);
        loop {
            tokio::select! {
                answer = &mut rx => return answer.unwrap_or(false),
                () = tokio::time::sleep(WATCHDOG) => {
                    if self.abandoned().is_some() {
                        return false;
                    }
                }
            }
        }
    }

    /// Hand a value to the consumer as the next event and wait until it asks
    /// for the one after (lockstep, no buffer). [`Closed`] when the stream is
    /// closed, or when a cancellation reached the turn - that request is then
    /// taken by this await, the one it landed on.
    pub(crate) async fn emit_value(&self, event: Box<dyn IntoPy>) -> Result<(), Closed> {
        let refused = || {
            if self.refuse_events.load(Ordering::Acquire) {
                self.cancel.try_take();
            }
            Err(Closed)
        };
        if self.closed.load(Ordering::Acquire) || self.refuse_events.load(Ordering::Acquire) {
            return refused();
        }
        let (ack, rx) = oneshot::channel();
        self.push(Request::Event { event, ack });
        if self.wait_ack(rx).await {
            Ok(())
        } else {
            refused()
        }
    }

    fn finish_into<T: Send + 'static>(
        tx: oneshot::Sender<Result<T, PortError>>,
        convert: impl FnOnce(Python<'_>, Bound<'_, PyAny>) -> Result<T, PortError> + Send + 'static,
    ) -> FinishCall {
        Box::new(move |py, result| {
            let out = match result {
                Ok(value) => convert(py, value.into_bound(py)),
                Err(err) => Err(port_error_from_py(py, err)),
            };
            let _ = tx.send(out);
        })
    }

    /// Call into the host inline: the consuming task makes the call with
    /// `make` and steps it itself; `convert` takes the value it returned
    /// (both on the loop's thread). The call is an
    /// [`Interruptible`](protocore::exec::cancel::Interruptible): `interrupt`
    /// throws a `CancelledError` into the host's code, which is then awaited
    /// to its end.
    pub(crate) fn inline<T: Send + 'static>(
        &self,
        make: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static,
        convert: impl FnOnce(Python<'_>, Bound<'_, PyAny>) -> Result<T, PortError> + Send + 'static,
    ) -> HostCall<T> {
        let (tx, rx) = oneshot::channel();
        let ctl = CallCtl::new();
        counters::INLINE_HOST_CALLS.bump();
        self.push(Request::Inline {
            make: Box::new(make),
            finish: Self::finish_into(tx, convert),
            ctl: ctl.clone(),
        });
        HostCall::new(self.me(), ctl, rx, CallKind::Inline)
    }

    /// A separate host task, made in the consumer's context the way the
    /// reference's `ensure_future` makes it. `interrupt` is `task.cancel()`.
    pub(crate) fn spawn_host<T: Send + 'static>(
        &self,
        make: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static,
        convert: impl FnOnce(Python<'_>, Bound<'_, PyAny>) -> Result<T, PortError> + Send + 'static,
    ) -> HostCall<T> {
        let (tx, rx) = oneshot::channel();
        let ctl = CallCtl::new();
        counters::BRANCH_HOST_TASKS.bump();
        self.push(Request::Spawn {
            make: Box::new(make),
            finish: Self::finish_into(tx, convert),
            ctl: ctl.clone(),
        });
        HostCall::new(self.me(), ctl, rx, CallKind::Task)
    }

    /// A sync method of a host object: the worker blocks until the
    /// consuming task has run the call (`tokio::task::block_in_place`, so the
    /// worker's other tasks move on). Off the runtime - a thread of the host
    /// that holds or can take the GIL - the call is made right there.
    pub(crate) fn inline_blocking<T: Send + 'static>(
        &self,
        make: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static,
        convert: impl FnOnce(Python<'_>, Bound<'_, PyAny>) -> Result<T, PortError> + Send + 'static,
    ) -> Result<T, PortError> {
        if !on_runtime_thread() {
            counters::SYNC_DIRECT_CALLS.bump();
            return py_try_enter(|py| match make(py) {
                Ok(value) => convert(py, value.into_bound(py)),
                Err(err) => Err(port_error_from_py(py, err)),
            })
            .map_err(HostError::into_port)?;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctl = CallCtl::new();
        let finish: FinishCall = Box::new(move |py, result| {
            let out = match result {
                Ok(value) => convert(py, value.into_bound(py)),
                Err(err) => Err(port_error_from_py(py, err)),
            };
            let _ = tx.send(out);
        });
        counters::INLINE_HOST_CALLS.bump();
        self.push(Request::Inline {
            make: Box::new(make),
            finish,
            ctl,
        });
        tokio::task::block_in_place(|| {
            loop {
                match rx.recv_timeout(WATCHDOG) {
                    Ok(out) => return out,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(err) = self.abandoned() {
                            return Err(err.into_port());
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(self.gone().into_port());
                    }
                }
            }
        })
    }

    /// Run `f` on the loop's thread, outside the consuming task (cancelling
    /// a host task, a timer); nothing waits for it.
    pub(crate) fn on_loop(&self, f: impl FnOnce(Python<'_>) + Send + 'static) {
        self.queue.push(LoopJob::Run(Box::new(f)));
    }

    fn finish(&self, result: DriveResult) {
        self.push(Request::Done(result));
    }
}

/// A native turn the bridge drives: built on the loop's thread, run on the
/// runtime.
pub(crate) trait TurnBody: Send + 'static {
    /// Admission, on the loop's thread at the first step: an error is raised
    /// from that step and the turn does not start.
    fn admit(&mut self, _py: Python<'_>) -> PyResult<()> {
        Ok(())
    }

    /// How the turn's events become Python objects.
    fn events(&self) -> EventToPy;

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult>;

    /// Whether this body is a turn. A native coroutine that only runs a
    /// step of the runtime for the host (a hook dispatch, a compaction
    /// tier) is not one: its drive does not count in `drives_total`.
    fn is_turn(&self) -> bool {
        true
    }
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "the native turn panicked".to_string()
    }
}

pub(crate) static TURNS_STARTED: AtomicU64 = AtomicU64::new(0);
pub(crate) static TURNS_FINISHED: AtomicU64 = AtomicU64::new(0);

/// Start `body` on the runtime, as code of its drive ([`TurnScope`]). A
/// panic inside the turn ends it with [`TurnFailure::Panic`] through the same
/// path as any other error.
pub(crate) fn launch(body: Box<dyn TurnBody>, drive: Drive) -> PyResult<()> {
    let is_turn = body.is_turn();
    let fut = body.run(drive.clone());
    let queue = drive.queue.clone();
    let id = drive.id();
    TURNS_STARTED.fetch_add(1, Ordering::Relaxed);
    // Every turn counts here; only the engine's turn body counts a native
    // turn (`counters::note_native_turn`). A body that is not a turn counts
    // in neither.
    if is_turn {
        counters::DRIVES_TOTAL.bump();
    }
    runtime::spawn(async move {
        let scoped = TurnScope::run(id, AssertUnwindSafe(fut).catch_unwind());
        let out = crate::log_bridge::scoped(queue, scoped).await;
        let result = match out {
            Ok(result) => result,
            Err(payload) => Err(TurnFailure::Panic(panic_message(payload))),
        };
        TURNS_FINISHED.fetch_add(1, Ordering::Relaxed);
        drive.finish(result);
    })
}
