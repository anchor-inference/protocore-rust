// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One drive of an engine (a `run`, a `resume`, …) as the turn and its
//! ports see it: where its events go, how it is cancelled, which host it
//! runs for, and the witness [`CallCx`] every port call takes.
//!
//! The signatures of [`DriveScope`] and [`CallCx`] are what the binding's
//! bridge builds on; they change only together with it.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use arc_swap::{ArcSwap, Guard};
use futures::future::BoxFuture;

use super::contract::{Event, TurnEvent};
use super::snapshot::SnapshotEvent;
use super::{PortError, PortFuture, Ports};
use crate::exec::cancel::{CancelSignal, Detach};
use crate::exec::emitter::{self, Closed, Emitter, EventPull};

/// What a drive offers the turn running in it.
pub trait DriveScope: Send + Sync + 'static {
    /// `yield event` of the reference's turn generator: hand the event to the
    /// consumer and wait until it asks for the next one (lockstep, no
    /// buffer). [`Closed`] when the consumer closed the stream; the turn then
    /// runs its teardown and emits nothing more.
    fn emit(&self, ev: TurnEvent) -> BoxFuture<'_, Result<(), Closed>>;

    /// The drive's cancellation: one request per `Task.cancel()` of the
    /// consumer, consumed by the cancellable await the turn stands on.
    fn cancel(&self) -> &CancelSignal;

    /// The host's side of the drive — for the binding, the trampoline that
    /// runs a host call in the consumer's task. `None` for a Rust host.
    fn host(&self) -> Option<&(dyn Any + Send + Sync)>;

    /// The exception the consumer threw in at the event it was handed
    /// (`athrow` of the reference's generator), taken: the event's
    /// [`emit`](Self::emit) answered [`Closed`] for it, and the drive accepts
    /// events again from here on. `None` when nothing was thrown (a close,
    /// a cancellation), and always for a scope whose consumer cannot throw.
    fn take_thrown(&self) -> Option<PortError> {
        None
    }

    /// Keep `work` running to its end beside the turn and after it: the
    /// task `asyncio.shield` leaves behind, the branches a fail-fast
    /// `asyncio.gather` leaves running. Nobody waits for it and nothing
    /// cancels it; what it asks of the host is answered for as long as the
    /// host is there. By default it is a task of the runtime the turn is
    /// polled on, which runs beside the turn, not interleaved with it at its
    /// awaits. Polled outside a runtime there is nowhere to keep it: the work
    /// is lost, and that is an error, never silent (an ERROR record, and a
    /// panic in a debug build).
    fn detach(&self, work: BoxFuture<'static, ()>) {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => drop(handle.spawn(work)),
            Err(_) => {
                drop(work);
                tracing::error!(
                    target: "protocore.native",
                    "work a turn left running was dropped: the turn is polled outside a tokio \
                     runtime and its drive keeps no work of its own"
                );
                if cfg!(debug_assertions) {
                    panic!("work a turn left running was dropped: no tokio runtime to keep it");
                }
            }
        }
    }
}

/// The identity of one drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DriveId(u64);

impl DriveId {
    /// A fresh identity, never handed out before in this process.
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        DriveId(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// The number.
    pub fn get(self) -> u64 {
        self.0
    }
}

tokio::task_local! {
    static CURRENT_DRIVE: DriveId;
}

/// Which drive the running code belongs to.
///
/// `engine.stop()` in the reference cancels the drive's task unless it is
/// called from that very task (`runtime/query_engine.py:2350-2353`): code of
/// the turn itself only sets the flag. A Rust host's `stop()` asks
/// [`TurnScope::current`] to tell the two apart; the turn runs inside
/// [`TurnScope::run`].
pub struct TurnScope;

impl TurnScope {
    /// Run `f` as code of drive `id`.
    pub async fn run<F: std::future::Future>(id: DriveId, f: F) -> F::Output {
        CURRENT_DRIVE.scope(id, f).await
    }

    /// The drive the current task is running, if any.
    pub fn current() -> Option<DriveId> {
        CURRENT_DRIVE.try_get().ok()
    }
}

/// The witness every port method takes: proof that the caller holds no
/// native lock (the engine's state is reached through a closure that
/// borrows the drive's `CallCx` mutably), and the drive the call is made
/// for.
///
/// Not `Clone`: a branch of a parallel batch gets its own through
/// [`fork`](Self::fork).
pub struct CallCx {
    scope: Arc<dyn DriveScope>,
    ports: Arc<ArcSwap<Ports>>,
    ids: Arc<CallIds>,
    branch: u32,
    delivery: Delivery,
    throw_abandons: bool,
}

/// How the events a turn yields reach the drive's consumer, chosen once when
/// the drive is opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Delivery {
    /// Through the engine's public delivery boundary
    /// (`_project_public_turn_event`): what `QueryEngine.run` and `_query`
    /// hand their consumer.
    #[default]
    Projected,
    /// As the turn yields them, before that boundary: what `_query_raw` and
    /// `_stream_one_assistant_message` hand theirs.
    Raw,
}

struct CallIds {
    drive: DriveId,
    run_id: String,
    tenant_id: String,
    branches: AtomicU32,
    /// An exception the consumer threw in was raised at an event's `yield`
    /// and has not been asked about since ([`CallCx::took_thrown`]).
    threw: AtomicBool,
}

impl CallCx {
    /// The witness of a new drive: branch 0.
    pub fn new(
        scope: Arc<dyn DriveScope>,
        ports: Arc<ArcSwap<Ports>>,
        drive: DriveId,
        run_id: impl Into<String>,
        tenant_id: impl Into<String>,
    ) -> Self {
        Self {
            scope,
            ports,
            ids: Arc::new(CallIds {
                drive,
                run_id: run_id.into(),
                tenant_id: tenant_id.into(),
                branches: AtomicU32::new(0),
                threw: AtomicBool::new(false),
            }),
            branch: 0,
            delivery: Delivery::Projected,
            throw_abandons: false,
        }
    }

    /// The same witness with its events delivered as `delivery` says; set
    /// once, when the drive is opened, and kept by every [`fork`](Self::fork).
    pub fn with_delivery(mut self, delivery: Delivery) -> Self {
        self.delivery = delivery;
        self
    }

    /// How this drive's events reach its consumer.
    pub fn delivery(&self) -> Delivery {
        self.delivery
    }

    /// Whether an exception the consumer throws in at an event is left for
    /// the code that opened the drive ([`set_throw_abandons`](Self::set_throw_abandons)).
    pub fn throw_abandons(&self) -> bool {
        self.throw_abandons
    }

    /// Note that the error raised at an event's `yield` is an exception the
    /// consumer threw in ([`took_thrown`](Self::took_thrown)).
    pub fn note_thrown(&self) {
        self.ids.threw.store(true, Ordering::Relaxed);
    }

    /// Whether the error the turn is unwinding with was thrown in by the
    /// consumer at an event's `yield` since the last time this was asked.
    pub fn took_thrown(&self) -> bool {
        self.ids.threw.swap(false, Ordering::Relaxed)
    }

    /// Leave an exception the consumer throws in at an event to the code
    /// that opened the drive (`true`): the turn under way ends as a close
    /// does, and that code takes the exception itself
    /// ([`DriveScope::take_thrown`]) - `_query_raw` catches what its own
    /// `yield` raises and abandons the turn it was iterating. Otherwise the
    /// exception is raised at the event's `yield`. Kept by every
    /// [`fork`](Self::fork) made after it.
    pub fn set_throw_abandons(&mut self, abandons: bool) {
        self.throw_abandons = abandons;
    }

    /// The witness of one more branch of the same drive (a branch of a
    /// parallel batch, of a subagent fan-out).
    pub fn fork(&self) -> CallCx {
        let branch = self.ids.branches.fetch_add(1, Ordering::Relaxed) + 1;
        CallCx {
            scope: self.scope.clone(),
            ports: self.ports.clone(),
            ids: self.ids.clone(),
            branch,
            delivery: self.delivery,
            throw_abandons: self.throw_abandons,
        }
    }

    /// The engine's ports as they are now. Read at the point of each call —
    /// an assignment of a port in the middle of a turn is seen by the next
    /// call — and not kept across an await.
    pub fn ports(&self) -> PortsRef<'_> {
        PortsRef {
            guard: self.ports.load(),
            _cx: PhantomData,
        }
    }

    /// The drive's scope: its cancellation and what runs beside it.
    pub fn scope(&self) -> &Arc<dyn DriveScope> {
        &self.scope
    }

    /// The drive's cancellation signal.
    pub fn cancel(&self) -> &CancelSignal {
        self.scope.cancel()
    }

    /// The host's own context of the call, when it gave one.
    pub fn host(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.scope.host()
    }

    /// The drive the call is made in.
    pub fn drive(&self) -> DriveId {
        self.ids.drive
    }

    /// 0 for the drive itself, then one number per [`fork`](Self::fork).
    pub fn branch(&self) -> u32 {
        self.branch
    }

    /// The run the call is made for.
    pub fn run_id(&self) -> &str {
        &self.ids.run_id
    }

    /// The tenant of that run.
    pub fn tenant_id(&self) -> &str {
        &self.ids.tenant_id
    }

    /// [`DriveScope::emit`] of the drive.
    pub fn emit(&self, ev: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        self.scope.emit(ev)
    }

    /// Where work this drive leaves running goes
    /// ([`DriveScope::detach`]), as the [`Detach`] `shield` and a fail-fast
    /// `gather` hand it to.
    pub fn keeper(&self) -> DriveKeeper {
        DriveKeeper(self.scope.clone())
    }
}

/// The [`Detach`] of a drive: [`DriveScope::detach`].
pub struct DriveKeeper(Arc<dyn DriveScope>);

impl DriveKeeper {
    /// The keeper of `scope`, for code that holds the drive itself.
    pub fn of(scope: Arc<dyn DriveScope>) -> Self {
        Self(scope)
    }
}

impl Detach for DriveKeeper {
    fn detach(&self, work: BoxFuture<'static, ()>) {
        self.0.detach(work);
    }
}

/// The ports of the engine at one moment, borrowed for no longer than the
/// [`CallCx`] it came from.
pub struct PortsRef<'a> {
    guard: Guard<Arc<Ports>>,
    _cx: PhantomData<&'a CallCx>,
}

impl std::ops::Deref for PortsRef<'_> {
    type Target = Ports;

    fn deref(&self) -> &Ports {
        &self.guard
    }
}

impl PortsRef<'_> {
    /// The whole set, to keep past this borrow.
    pub fn to_arc(&self) -> Arc<Ports> {
        Arc::clone(&self.guard)
    }
}

/// A drive without a host: events go to an [`EventPull`], cancellation is
/// requested on [`cancel`](DriveScope::cancel). The scope of a Rust host and
/// of the crate's tests.
pub struct NativeDrive {
    emitter: Emitter<TurnEvent>,
    cancel: CancelSignal,
}

impl NativeDrive {
    /// A drive and its consumer's end.
    pub fn open() -> (Arc<NativeDrive>, EventPull<TurnEvent>) {
        let (emitter, pull) = emitter::channel();
        (
            Arc::new(NativeDrive {
                emitter,
                cancel: CancelSignal::new(),
            }),
            pull,
        )
    }
}

impl DriveScope for NativeDrive {
    fn emit(&self, ev: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        Box::pin(self.emitter.emit(ev))
    }

    fn cancel(&self) -> &CancelSignal {
        &self.cancel
    }

    fn host(&self) -> Option<&(dyn Any + Send + Sync)> {
        None
    }
}

/// `RunScopedState.cancel_event` (`contracts/run_state.py`): an
/// `asyncio.Event` of the host, or `None` on the run state. When present, a
/// tool runs raced against it (`runtime/tool_dispatch.py:280-340`).
pub trait CancelEventPort: Send + Sync {
    /// `cancel_event.is_set()` — sync.
    fn is_set(&self, cx: &CallCx) -> Result<bool, PortError>;
    /// `await cancel_event.wait()` — for a host event, a task of the host.
    fn wait<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()>;
}

/// `IEventStream` (`contracts/events.py:168`).
pub trait EventStream: Send + Sync {
    /// `async def emit(event)` (`:171`).
    fn emit<'a>(&'a self, cx: &CallCx, event: Event) -> PortFuture<'a, ()>;
    /// `emit` of a `state_snapshot` event whose history may not be dumped
    /// yet. A stream that keeps events may hold it as it is; every other
    /// one is handed the whole event, as `emit` would have been.
    fn emit_snapshot<'a>(&'a self, cx: &CallCx, event: SnapshotEvent) -> PortFuture<'a, ()> {
        self.emit(cx, event.materialize())
    }
    /// `def subscribe(run_id, tenant_id, *, from_event_id=None) ->
    /// AsyncIterator[Event]` (`:183`).
    fn subscribe(
        &self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        from_event_id: Option<&str>,
    ) -> Result<Box<dyn PortStream<Event>>, PortError>;
    /// `async def trim(run_id, tenant_id, *, max_len)` (`:197`).
    fn trim<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        max_len: i64,
    ) -> PortFuture<'a, ()>;
}

/// An async iterator of the host or of the crate: `__anext__` and
/// `aclose()`.
pub trait PortStream<T>: Send {
    /// `await it.__anext__()`; `Ok(None)` at `StopAsyncIteration`.
    fn next<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, Option<T>>;
    /// `await it.aclose()`; the stream yields nothing afterwards.
    fn aclose<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, ()>;

    /// `aclose()` under `closing_as_stream_cut(notice)`: the loop stops
    /// reading a message and closes the provider's stream as a stream cut. A
    /// provider that accounts for the cut call settles it and records what it
    /// settled on `notice`; a stream that does not, and every stream that is
    /// not a provider's, closes as it always did. A stream that holds another
    /// stream closes it as a cut too.
    fn aclose_cut<'a>(
        &'a mut self,
        cx: &CallCx,
        notice: &'a mut crate::contracts::llm::StreamCutNotice,
    ) -> PortFuture<'a, ()> {
        let _ = notice;
        self.aclose(cx)
    }
}
