// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One drive of a native turn: what the turn asks the task that consumes it
//! for, and how it waits for the answer.
//!
//! The turn never runs Python on a thread of the runtime. Whatever the
//! reference does inline in the body of a turn - an event it yields, a
//! tool, hook, policy or store it awaits - the turn puts as a [`Request`]
//! on its drive; the task that awaits `turn.next()` takes the request in
//! [`super::turn_stream`] and runs it itself, in its own context and as its
//! own `current_task()`. A separate host task is made only where the
//! reference makes one ([`DriveShared::spawn_host`]).
//!
//! The turn's future is polled by that same task while it is in a step of
//! its own, and by a task of the runtime the rest of the time
//! ([`super::turn_task`]). Polled by the consumer, the turn is on the
//! loop's thread: a sync method of a port is then a plain call, and a
//! request is taken by the step that polled, with no thread woken. Polled
//! on a worker, the turn wakes the loop for a request and the worker waits
//! for the answer.
//!
//! A branch of a `gather` (`protocore::exec::join`) is a task of its own in
//! the reference. A call into the host that native code of a branch makes
//! inline is therefore run as a task of the host too, made on the loop's
//! thread in the branch's own context - a copy of the consumer's context
//! taken at the branch's first call - so the branches of a batch wait on the
//! host side by side and none of them waits behind the consumer's task.
//!
//! What the turn reads from the loop without the consumer - the loop's time,
//! a copy of the consumer's context - is a job of the loop's queue
//! ([`DriveShared::on_loop_blocking`]), which the loop runs even while the
//! consumer is stepping a host coroutine that does not return.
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
use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::task::{Context, Poll};
use std::time::Duration;

use super::handoff;
use crossbeam_queue::SegQueue;
use futures::FutureExt;
use futures::future::BoxFuture;
use protocore::exec::cancel::CancelSignal;
use protocore::exec::emitter::Closed;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::TurnEvent;
use protocore::ports::{DriveId, DriveScope, PortError, TurnScope};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyTuple};

use super::counters;
use super::gil::py_try_enter;
use super::host_call::{CallKind, HostCall, Start};
use super::host_error::{HostError, new_cancelled, port_error_from_py};
use super::loop_queue::{LoopJob, QueueCore, upgrade};
use super::profile::{Clock, Span};
use super::runtime::{self, on_runtime_thread};
use super::spin::Spinner;
use super::turn_task::{self, Inline, TurnTask};

/// How long a wait for the host goes before it looks whether the host's loop
/// is still there (a constant of the binding, not a runtime constant: it
/// guards the bridge, not the turn).
pub(crate) const WATCHDOG: Duration = Duration::from_millis(500);

/// A value the turn hands to the host, made a Python object on the loop's
/// thread.
pub(crate) trait IntoPy: Send {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>>;

    /// What the value is, for the profile of a drive.
    fn label(&self) -> String {
        String::from("value")
    }
}

impl IntoPy for Py<PyAny> {
    fn into_py(self: Box<Self>, _py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(*self)
    }
}

/// What a drive runs on the thread that just ran code of the host, with
/// the GIL, before native code of the turn goes on: the body's way to take
/// in what that code changed without a call the extension saw
/// ([`TurnBody::after_host`]). It answers how long it took, nothing when it
/// had nothing to look at: a step of the consumer does not count that time
/// as the turn's work.
pub(crate) type AfterHost = Box<dyn Fn(Python<'_>) -> Duration + Send + Sync>;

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

    fn label(&self) -> String {
        format!("{:?}", self.event.kind)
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
        ack: handoff::Sender<bool>,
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

impl Request {
    /// What the request is, for the profile of a drive.
    fn label(&self) -> String {
        match self {
            Request::Event { event, .. } => event.label(),
            Request::Inline { .. } => String::from("inline call"),
            Request::Spawn { .. } => String::from("host task"),
            Request::Done(_) => String::from("done"),
        }
    }
}

/// What only the loop's thread touches, behind a leaf lock so the drive can
/// be shared with the worker.
#[derive(Default)]
pub(crate) struct LoopSlot {
    /// The future the consuming task waits on while the turn works.
    pub(crate) waiting: Option<Py<PyAny>>,
    /// The call being stepped inline and the future it waits on.
    pub(crate) inline: Option<(u64, Option<Py<PyAny>>)>,
    /// The consumer's task (`asyncio.current_task()` at the first step).
    pub(crate) task: Option<Py<PyAny>>,
    /// The context of each branch of a gather that called into the host:
    /// branch number -> `contextvars.Context`.
    pub(crate) branch_contexts: HashMap<u64, Py<PyAny>>,
    /// A copy of the consumer's context for the sync calls made right on a
    /// worker (`thread_safe` objects), taken once per drive.
    pub(crate) consumer_context: Option<Arc<Py<PyAny>>>,
    /// The callable that wakes the consuming task, for `loop.call_soon`.
    pub(crate) waker_callback: Option<Py<PyAny>>,
}

tokio::task_local! {
    /// The drive whose turn the current task of the runtime runs.
    static CURRENT: Drive;
}

/// The drive whose turn this task of the runtime runs: what a primitive that
/// gets no `CallCx` calls the host through. `None` off a turn.
pub(crate) fn current_drive() -> Option<Drive> {
    CURRENT.try_with(Clone::clone).ok()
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
    /// Calls of gather branches not yet handed to the loop.
    branch_starts: LevelLock<Vec<BranchStart>>,
    /// Events the host made that native code is handing on, with the host's
    /// objects: an event emitted unchanged reaches the consumer as that
    /// object (`async for e in source: yield e`).
    origins: LevelLock<Vec<(TurnEvent, Py<PyAny>)>>,
    /// The worker's spin on the consumer's answer to an event.
    ack_spin: Spinner,
    /// The loop's spin on the turn's next request.
    request_spin: Spinner,
    /// The consumer is in a step: it looks at the requests before it
    /// leaves, so a request needs no wake-up of the loop.
    attending: AtomicBool,
    /// The turn's future and who polls it, once the turn is launched.
    task: OnceLock<Arc<TurnTask>>,
    /// The body's [`AfterHost`], when it has one.
    after_host: OnceLock<AfterHost>,
    /// The stopwatch of the turn's side of the handshake.
    pub(crate) turn_clock: Clock,
    /// The stopwatch of the consumer's side.
    pub(crate) step_clock: Clock,
}

/// The start of one call of a gather branch, on the loop's thread.
type BranchStart = Box<dyn FnOnce(Python<'_>) + Send>;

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
        branch_starts: LevelLock::new(Level::Cell, Vec::new()),
        origins: LevelLock::new(Level::Cell, Vec::new()),
        ack_spin: Spinner::new(),
        request_spin: Spinner::new(),
        attending: AtomicBool::new(false),
        task: OnceLock::new(),
        after_host: OnceLock::new(),
        turn_clock: Clock::new(),
        step_clock: Clock::new(),
    })
}

impl DriveScope for DriveShared {
    fn emit(&self, ev: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        let value: Box<dyn IntoPy> = match self.origin_of(&ev) {
            Some(object) => Box::new(object),
            None => Box::new(EventValue {
                event: ev,
                convert: self.events,
            }),
        };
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

    pub(crate) fn me(&self) -> Drive {
        self.me
            .upgrade()
            .expect("a drive is used only while somebody holds it")
    }

    /// This drive, shared.
    pub(crate) fn handle(&self) -> Drive {
        self.me()
    }

    /// Remember that `event` is the host's `object`, until it is emitted or
    /// forgotten.
    pub(crate) fn remember_origin(&self, event: &TurnEvent, object: Py<PyAny>) {
        self.origins.with(|o| o.push((event.clone(), object)));
    }

    /// Forget the host's object of the event with id `id`, if it is still
    /// remembered (the event was dropped or changed on its way).
    pub(crate) fn forget_origin(&self, id: &str) {
        let gone = self.origins.with(|o| {
            o.iter()
                .position(|(e, _)| e.id == id)
                .map(|at| o.swap_remove(at))
        });
        drop(gone);
    }

    /// The host's object of `event`, when the host made exactly this event.
    fn origin_of(&self, event: &TurnEvent) -> Option<Py<PyAny>> {
        let found = self.origins.with(|o| {
            if o.is_empty() {
                return None;
            }
            o.iter()
                .position(|(e, _)| e.id == event.id)
                .map(|at| o.swap_remove(at))
        })?;
        (found.0 == *event).then_some(found.1)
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

    /// A callable of the loop's thread that wakes the consuming task
    /// ([`Self::wake_on_loop`]), made once per drive.
    pub(crate) fn waker_callback(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(found) = self
            .slot
            .with(|s| s.waker_callback.as_ref().map(|c| c.clone_ref(py)))
        {
            return Ok(found);
        }
        let drive = self.me.clone();
        let made = PyCFunction::new_closure(
            py,
            Some(c"_wake_consumer"),
            None,
            move |args: &Bound<'_, PyTuple>, _kw: Option<&Bound<'_, PyDict>>| {
                if let Some(drive) = drive.upgrade() {
                    drive.wake_on_loop(args.py());
                }
            },
        )?
        .into_any()
        .unbind();
        let kept = made.clone_ref(py);
        // Released after the lock (see `turn_stream::set_inline`).
        let previous = self.slot.with(|s| s.waker_callback.replace(kept));
        drop(previous);
        Ok(made)
    }

    /// Remember the consumer's task, on the loop's thread at the first step.
    pub(crate) fn set_consumer_task(&self, task: Option<Py<PyAny>>) {
        let previous = self.slot.with(|s| std::mem::replace(&mut s.task, task));
        drop(previous);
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
        self.turn_clock.lap_work(|| req.label());
        self.requests.push(req);
        if self.orphaned.load(Ordering::Acquire) {
            self.drain();
            return;
        }
        // Pairs with the fence of `leave_step`: either the consumer is
        // still in its step and finds the request, or this sees it left and
        // wakes the loop.
        std::sync::atomic::fence(Ordering::SeqCst);
        if self.attending.load(Ordering::SeqCst) {
            return;
        }
        self.queue.push(LoopJob::Wake(self.me()));
    }

    /// The consumer enters a step: the turn is its to poll, and a request
    /// needs no wake-up.
    pub(crate) fn enter_step(&self) {
        self.attending.store(true, Ordering::SeqCst);
        if let Some(task) = self.task.get() {
            task.attend();
        }
    }

    /// The consumer leaves its step: the turn is the runtime's to poll, and
    /// a request pushed from now on wakes the loop. One pushed before - the
    /// caller looks ([`Self::has_request`]) after this.
    pub(crate) fn leave_step(&self) {
        self.attending.store(false, Ordering::SeqCst);
        std::sync::atomic::fence(Ordering::SeqCst);
        if let Some(task) = self.task.get() {
            task.leave();
        }
    }

    /// The consumer leaves its step only to let the loop run its other
    /// tasks once: the turn stays its own, and a request pushed meanwhile
    /// wakes the loop.
    pub(crate) fn pause_step(&self) {
        self.attending.store(false, Ordering::SeqCst);
    }

    /// Whether the consumer polls this turn.
    pub(crate) fn consumer_polls(&self) -> bool {
        self.task.get().is_some_and(|task| task.inline())
    }

    /// Whether somebody is polling the turn right now.
    #[cfg(feature = "rt-testing")]
    pub(crate) fn polled_now(&self) -> bool {
        self.task.get().is_some_and(|task| task.polled_now())
    }

    /// Poll the turn in the consumer's step.
    pub(crate) fn poll_inline(&self) -> Inline {
        struct Rewake<'a>(&'a QueueCore);
        impl Drop for Rewake<'_> {
            fn drop(&mut self) {
                // A poll that unwinds leaves the step: what it pushed
                // without a wake-up is the loop's to run.
                if std::thread::panicking() {
                    self.0.wake_for_pushed();
                }
            }
        }
        let Some(task) = self.task.get() else {
            return Inline::Remote;
        };
        let _rewake = Rewake(&self.queue);
        task.poll_inline(&self.queue)
    }

    /// Whether the turn was woken and not polled since.
    pub(crate) fn woken(&self) -> bool {
        self.task.get().is_some_and(|task| task.notified())
    }

    /// Wake the loop for the consumer: a request waits for it.
    pub(crate) fn wake_consumer(&self) {
        self.queue.push(LoopJob::Wake(self.me()));
    }

    /// Nobody will consume the stream again: every request is refused and
    /// the runtime takes the turn to its end.
    pub(crate) fn orphan(&self) {
        self.closed.store(true, Ordering::Release);
        self.orphaned.store(true, Ordering::Release);
        self.attending.store(false, Ordering::SeqCst);
        self.drain();
        if let Some(task) = self.task.get() {
            task.orphan();
        }
    }

    /// Code of the host has just run on this thread: before the turn reads
    /// on, the body takes in what it changed ([`AfterHost`]). Called where
    /// such code hands back to the turn - the consumer's step, the answer
    /// of a call into the host, a call made right in the turn's poll.
    pub(crate) fn after_host(&self, py: Python<'_>) -> Duration {
        match self.after_host.get() {
            Some(hook) => hook(py),
            None => Duration::ZERO,
        }
    }

    /// Run what the turn queued for the loop, when the consumer of that
    /// loop is polling the turn on this thread: before a call the turn
    /// makes right here, as the loop would have run it before the request.
    fn settle(&self, py: Python<'_>) {
        if self.queue.has_jobs() && turn_task::serves(&self.queue) {
            self.queue.pump(py);
        }
    }

    /// On the loop's thread, in the consumer's step: spin for the turn's
    /// next request ([`super::spin`]). `true` when a request is there; what
    /// the turn queued for the loop before it (its log records) has then
    /// run, as the wake-up would have run it first.
    pub(crate) fn spin_for_request(&self) -> bool {
        self.request_spin
            .spin(|| (!self.requests.is_empty()).then_some(()))
            .is_some()
    }

    /// Whether a request waits for the consumer.
    pub(crate) fn has_request(&self) -> bool {
        !self.requests.is_empty()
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

    async fn wait_ack(&self, rx: handoff::Receiver<bool>) -> bool {
        // A turn the consumer polls does not spin for its answer on a
        // worker either: the consumer, back in its step, takes the turn
        // over, which it cannot while a worker holds it in a spin.
        let spun = if self.consumer_polls() {
            None
        } else {
            self.ack_spin.spin(|| rx.try_recv())
        };
        let answer = match spun {
            Some(answer) => answer.unwrap_or(false),
            None => {
                AckWait {
                    drive: self,
                    rx,
                    watchdog: None,
                }
                .await
            }
        };
        self.turn_clock.lap(Span::AckWait);
        answer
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
        let (ack, rx) = handoff::channel();
        self.push(Request::Event { event, ack });
        if self.wait_ack(rx).await {
            Ok(())
        } else {
            refused()
        }
    }

    fn finish_into<T: Send + 'static>(
        &self,
        tx: handoff::Sender<Result<T, PortError>>,
        convert: impl FnOnce(Python<'_>, Bound<'_, PyAny>) -> Result<T, PortError> + Send + 'static,
    ) -> FinishCall {
        let me = self.me();
        Box::new(move |py, result| {
            me.after_host(py);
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
    ///
    /// The call starts at its first poll. First polled by code of a branch of
    /// a gather ([`current_branch`]), it is a task of the host in the
    /// branch's context instead ([`Self::start_branch`]), as the branch is a
    /// task in the reference.
    ///
    /// [`current_branch`]: protocore::exec::join::current_branch
    pub(crate) fn inline<T: Send + 'static>(
        &self,
        make: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static,
        convert: impl FnOnce(Python<'_>, Bound<'_, PyAny>) -> Result<T, PortError> + Send + 'static,
    ) -> HostCall<T> {
        let (tx, rx) = handoff::channel();
        let ctl = CallCtl::new();
        let finish = self.finish_into(tx, convert);
        let make: MakeCall = Box::new(make);
        let me = self.me();
        let call_ctl = ctl.clone();
        let start: Start = Box::new(move |branch| match branch {
            Some(branch) => {
                me.start_branch(branch, make, finish, call_ctl);
                CallKind::Task
            }
            None => {
                counters::INLINE_HOST_CALLS.bump();
                me.push(Request::Inline {
                    make,
                    finish,
                    ctl: call_ctl,
                });
                CallKind::Inline
            }
        });
        HostCall::new(self.me(), ctl, rx, start)
    }

    /// A separate host task, made in the consumer's context the way the
    /// reference's `ensure_future` makes it. `interrupt` is `task.cancel()`.
    pub(crate) fn spawn_host<T: Send + 'static>(
        &self,
        make: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static,
        convert: impl FnOnce(Python<'_>, Bound<'_, PyAny>) -> Result<T, PortError> + Send + 'static,
    ) -> HostCall<T> {
        let (tx, rx) = handoff::channel();
        let ctl = CallCtl::new();
        let finish = self.finish_into(tx, convert);
        let make: MakeCall = Box::new(make);
        let me = self.me();
        let call_ctl = ctl.clone();
        let start: Start = Box::new(move |_branch| {
            counters::BRANCH_HOST_TASKS.bump();
            me.push(Request::Spawn {
                make,
                finish,
                ctl: call_ctl,
            });
            CallKind::Task
        });
        HostCall::new(self.me(), ctl, rx, start)
    }

    /// A call of code of branch `branch` of a gather: a task of the host,
    /// made on the loop's thread (a job of the loop's queue, so it does not
    /// wait for the consumer), in the branch's context. The call is made in
    /// that context too, so a sync callable runs there. `interrupt` is
    /// `task.cancel()`.
    ///
    /// The calls the branches of one gather start in one round of its polls
    /// go to the loop as one job, so their tasks are made in one step of the
    /// loop and start together, as the tasks `asyncio.gather` makes do.
    fn start_branch(&self, branch: u64, make: MakeCall, finish: FinishCall, ctl: Arc<CallCtl>) {
        counters::BRANCH_HOST_TASKS.bump();
        let me = self.me();
        let job: BranchStart =
            Box::new(move |py| me.start_branch_call(py, branch, make, finish, ctl));
        let first = self.branch_starts.with(|starts| {
            starts.push(job);
            starts.len() == 1
        });
        if first {
            let me = self.me();
            protocore::exec::join::at_round_end(move || me.flush_branch_starts());
        }
    }

    /// Hand the branch starts gathered so far to the loop, in one job. A job
    /// dropped with a gone queue drops the calls' `finish`: they fail as
    /// calls to a gone host.
    fn flush_branch_starts(&self) {
        let starts = self.branch_starts.with(std::mem::take);
        if starts.is_empty() {
            return;
        }
        self.on_loop(move |py| {
            for start in starts {
                start(py);
            }
        });
    }

    /// The context of branch `branch`: a copy of the consumer task's context
    /// at the branch's first call, kept for the branch's later calls.
    fn branch_context(
        &self,
        py: Python<'_>,
        branch: u64,
        task: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        if let Some(found) = self
            .slot
            .with(|s| s.branch_contexts.get(&branch).map(|c| c.clone_ref(py)))
        {
            return Ok(found);
        }
        let made = task
            .call_method0("get_context")?
            .call_method0("copy")?
            .unbind();
        let kept = made.clone_ref(py);
        // Released after the lock (see `turn_stream::set_inline`).
        let previous = self.slot.with(|s| s.branch_contexts.insert(branch, kept));
        drop(previous);
        Ok(made)
    }

    fn start_branch_call(
        &self,
        py: Python<'_>,
        branch: u64,
        make: MakeCall,
        finish: FinishCall,
        ctl: Arc<CallCtl>,
    ) {
        if ctl.cancel_requested.load(Ordering::Acquire) || self.orphaned.load(Ordering::Acquire) {
            return finish(py, Err(new_cancelled(py)));
        }
        let task = self.slot.with(|s| s.task.as_ref().map(|t| t.clone_ref(py)));
        let Some(task) = task else {
            // No task whose context a branch copies (a drive stepped outside
            // a task): the consumer makes the task, in its own context.
            self.push(Request::Spawn { make, finish, ctl });
            return;
        };
        let Some(event_loop) = upgrade(py, &self.queue.event_loop_ref()) else {
            return finish(
                py,
                Err(PyRuntimeError::new_err("the drive's event loop is closed")),
            );
        };
        let context = match self.branch_context(py, branch, task.bind(py)) {
            Ok(c) => c,
            Err(err) => return finish(py, Err(err)),
        };
        let context = context.bind(py);
        let made = match run_in_context(py, context, make) {
            Ok(made) => made.into_bound(py),
            Err(err) => return finish(py, Err(err)),
        };
        let started = (|| -> PyResult<Option<Bound<'_, PyAny>>> {
            let asyncio = py.import("asyncio")?;
            if asyncio.call_method1("iscoroutine", (&made,))?.is_truthy()? {
                let kwargs = PyDict::new(py);
                kwargs.set_item("context", context)?;
                return Ok(Some(event_loop.call_method(
                    "create_task",
                    (&made,),
                    Some(&kwargs),
                )?));
            }
            if made.hasattr("__await__")? {
                return Ok(Some(asyncio.call_method1("ensure_future", (&made,))?));
            }
            Ok(None)
        })();
        match started {
            Ok(Some(task)) => attach_task(py, &task, finish, &ctl),
            Ok(None) => finish(py, Ok(made.unbind())),
            Err(err) => finish(py, Err(err)),
        }
    }

    /// Run `f` on the loop's thread as a job of its queue and wait for its
    /// answer, the worker blocking (`block_in_place`). The loop runs the job
    /// between two steps of its tasks, whatever the consumer is stepping;
    /// `None` when the loop is gone. Off the runtime the job runs right here.
    pub(crate) fn on_loop_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(Python<'_>) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        if !on_runtime_thread() {
            return py_try_enter(|py| {
                self.settle(py);
                f(py)
            })
            .ok()
            .flatten();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.on_loop(move |py| {
            let _ = tx.send(f(py));
        });
        tokio::task::block_in_place(|| {
            loop {
                match rx.recv_timeout(WATCHDOG) {
                    Ok(answer) => return answer,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if self.queue.loop_gone() {
                            return None;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
                }
            }
        })
    }

    /// A copy of the consumer's context, taken once per drive for the sync
    /// calls a worker makes itself: the consumer task's context, read on the
    /// loop's thread without waiting for the consumer; through the
    /// trampoline (`copy_context()` in the consumer) when there is no task.
    pub(crate) fn consumer_context(&self) -> Result<Arc<Py<PyAny>>, PortError> {
        if let Some(found) = self.slot.with(|s| s.consumer_context.clone()) {
            return Ok(found);
        }
        let me = self.me();
        let read = self.on_loop_blocking(move |py| {
            let task = me.slot.with(|s| s.task.as_ref().map(|t| t.clone_ref(py)))?;
            task.bind(py)
                .call_method0("get_context")
                .and_then(|c| c.call_method0("copy"))
                .ok()
                .map(|c| Arc::new(c.unbind()))
        });
        let context = match read {
            Some(context) => context,
            None => Arc::new(self.inline_blocking(
                |py| {
                    Ok(py
                        .import("contextvars")?
                        .call_method0("copy_context")?
                        .unbind())
                },
                |_py, value| Ok(value.unbind()),
            )?),
        };
        Ok(self
            .slot
            .with(|s| s.consumer_context.get_or_insert(context).clone()))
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
            // A call the turn makes while its consumer polls it runs in the
            // consumer's task, as one that goes through the queue does.
            if turn_task::in_turn_poll() {
                counters::INLINE_HOST_CALLS.bump();
            } else {
                counters::SYNC_DIRECT_CALLS.bump();
            }
            self.turn_clock.lap_work(|| String::from("sync call"));
            let out = py_try_enter(|py| {
                self.settle(py);
                let made = make(py);
                self.after_host(py);
                match made {
                    Ok(value) => convert(py, value.into_bound(py)),
                    Err(err) => Err(port_error_from_py(py, err)),
                }
            })
            .map_err(HostError::into_port);
            self.turn_clock.lap(Span::SyncCall);
            return out?;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctl = CallCtl::new();
        let me = self.me();
        let finish: FinishCall = Box::new(move |py, result| {
            me.after_host(py);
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
        let out = tokio::task::block_in_place(|| {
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
        });
        self.turn_clock.lap(Span::InlineWait);
        out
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

/// `context.run(make)`: the call is made in `context`.
pub(crate) fn run_in_context(
    py: Python<'_>,
    context: &Bound<'_, PyAny>,
    make: MakeCall,
) -> PyResult<Py<PyAny>> {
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
    Ok(context.call_method1("run", (thunk,))?.unbind())
}

/// Report the end of host task `task` through `finish` and let `ctl` cancel
/// it (`task.cancel()` at once when the turn already gave up on the call).
pub(crate) fn attach_task(
    py: Python<'_>,
    task: &Bound<'_, PyAny>,
    finish: FinishCall,
    ctl: &CallCtl,
) {
    let finish = LevelLock::new(Level::Cell, Some(finish));
    let callback = PyCFunction::new_closure(
        py,
        Some(c"_host_task_done"),
        None,
        move |args: &Bound<'_, PyTuple>, _kw: Option<&Bound<'_, PyDict>>| {
            let py = args.py();
            let Some(finish) = finish.with(Option::take) else {
                return;
            };
            let result = match args.get_item(0) {
                Ok(task) => task.call_method0("result").map(Bound::unbind),
                Err(err) => Err(err),
            };
            finish(py, result);
        },
    );
    match callback {
        Ok(cb) => {
            let _ = task.call_method1("add_done_callback", (cb,));
        }
        Err(err) => err.write_unraisable(py, Some(task)),
    }
    let task_ref = task.clone().unbind();
    ctl.task.with(|t| *t = Some(task_ref));
    if ctl.cancel_requested.load(Ordering::Acquire) {
        let _ = task.call_method0("cancel");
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

    /// What the drive runs after code of the host, on that code's thread
    /// ([`AfterHost`]); asked once, on the loop's thread, when the turn is
    /// launched. `None`: the body keeps nothing such code can change
    /// behind its back.
    fn after_host(&self, _py: Python<'_>) -> Option<AfterHost> {
        None
    }

    /// How many messages the history the turn works on holds, read after
    /// admission: what decides whether the consumer polls the turn itself
    /// ([`turn_task::inline_max_history`]). 0 for a body without one.
    fn history_len(&self) -> usize {
        0
    }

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
pub(crate) fn launch(py: Python<'_>, body: Box<dyn TurnBody>, drive: Drive) -> PyResult<()> {
    let is_turn = body.is_turn();
    if let Some(hook) = body.after_host(py) {
        let _ = drive.after_host.set(hook);
    }
    let remote_only =
        u64::try_from(body.history_len()).unwrap_or(u64::MAX) >= turn_task::inline_max_history();
    let runtime = runtime::handle()?;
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
    let current = drive.clone();
    let holder = drive.clone();
    let turn = Box::pin(async move {
        drive.turn_clock.restart();
        let scoped = TurnScope::run(
            id,
            CURRENT.scope(current, AssertUnwindSafe(fut).catch_unwind()),
        );
        let out = crate::log_bridge::scoped(queue, scoped).await;
        let result = match out {
            Ok(result) => result,
            Err(payload) => Err(TurnFailure::Panic(panic_message(payload))),
        };
        TURNS_FINISHED.fetch_add(1, Ordering::Relaxed);
        drive.finish(result);
    });
    let task = TurnTask::new(turn, runtime, remote_only);
    if holder.task.set(task.clone()).is_err() {
        return Err(PyRuntimeError::new_err("the drive already runs a turn"));
    }
    // The step that launches the turn is the consumer's: it polls first,
    // unless the turn is the runtime's alone.
    task.start();
    Ok(())
}

/// The turn's wait for the consumer's answer to an event. Polled on a
/// worker it looks, every [`WATCHDOG`], whether the consumer and its loop
/// are still there; polled by the consumer it needs no such look.
struct AckWait<'a> {
    drive: &'a DriveShared,
    rx: handoff::Receiver<bool>,
    watchdog: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Future for AckWait<'_> {
    type Output = bool;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<bool> {
        let this = &mut *self;
        if let Poll::Ready(answer) = Pin::new(&mut this.rx).poll(cx) {
            return Poll::Ready(answer.unwrap_or(false));
        }
        if !on_runtime_thread() {
            return Poll::Pending;
        }
        let watchdog = this
            .watchdog
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(WATCHDOG)));
        while watchdog.as_mut().poll(cx).is_ready() {
            if this.drive.abandoned().is_some() {
                return Poll::Ready(false);
            }
            let next = tokio::time::Instant::now() + WATCHDOG;
            watchdog.as_mut().reset(next);
        }
        Poll::Pending
    }
}
