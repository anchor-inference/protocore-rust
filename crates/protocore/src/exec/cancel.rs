// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cancellation of a turn, delivered the way asyncio delivers `Task.cancel()`.
//!
//! A request to cancel is **consumed** by the first cancellable await the turn
//! stands on: that await ends with [`Cancelled`] and the code after it runs as
//! usual until the next request comes. This is `Task.cancel()` on Python 3.12+:
//! one `CancelledError` thrown into the current `await`, nothing sticky. A
//! [`CancelSignal`] is made per drive (one `run`, `resume`, …), never per
//! engine, so the next drive never starts cancelled.
//!
//! What "stands on" means follows asyncio too: the inner future is polled
//! first, and an operation that finishes without suspending finishes even
//! when a request is pending — the request then waits for the next
//! suspension, as `_must_cancel` waits for the next `yield` of a coroutine.
//!
//! Two kinds of awaits are cancelled differently:
//!
//! * a native future is cancelled by dropping it, which is synchronous, so
//!   "cancel and wait for it" is the drop itself ([`cancellable`]);
//! * an operation of the host (a task on the host's event loop) is asked to
//!   stop with [`Interruptible::interrupt`] and then awaited until it ends; if
//!   it swallowed the cancellation and returned a value, that value is the
//!   outcome, as in asyncio ([`cancellable_task`]).
//!
//! `tokio_util::CancellationToken` is not used: once cancelled it stays
//! cancelled, which is not how asyncio delivers a cancellation.

use std::cell::RefCell;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::task::{Context, Poll};

use tokio::sync::Notify;

/// The outcome of a cancellable await that was cancelled: the Rust side of
/// `asyncio.CancelledError`. The binding keeps the Python exception object it
/// was delivered with and raises that same object when the turn ends with
/// this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cancelled")]
pub struct Cancelled;

/// Requests to cancel one drive, each delivered once.
///
/// [`request`](Self::request) is `Task.cancel()`: it adds one undelivered
/// request and wakes the await the drive stands on. The await consumes it
/// ([`cancellable`], [`cancellable_task`]).
#[derive(Debug)]
pub struct CancelSignal {
    /// Who this signal is, for work on its own ([`OnItsOwn`]) to tell the
    /// signal it does not take from any other: never handed out twice in a
    /// process, so a signal made where a dropped one lived is another one.
    id: u64,
    requested: AtomicU32,
    notify: Notify,
}

impl Default for CancelSignal {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            requested: AtomicU32::new(0),
            notify: Notify::new(),
        }
    }
}

impl CancelSignal {
    /// A signal with no request.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the drive to cancel: one more request for the next cancellable
    /// await to consume.
    pub fn request(&self) {
        self.requested.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    /// How many requests have not been delivered yet. None of them is for
    /// work on its own ([`OnItsOwn`]) this signal's drive left, which sees 0.
    pub fn pending(&self) -> u32 {
        if on_its_own(self.id) {
            return 0;
        }
        self.requested.load(Ordering::Acquire)
    }

    /// Deliver one request: `true` and one fewer pending when there was one.
    /// Work on its own ([`OnItsOwn`]) takes none of the drive that left it:
    /// such a request is for the task of the drive. A signal of its own (the
    /// one a timeout inside the work delivers through) it takes.
    pub fn try_take(&self) -> bool {
        if on_its_own(self.id) {
            return false;
        }
        self.requested
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
    }

    /// The waker list the cancellable awaits of this module and of
    /// [`join`](super::join) register with.
    pub(crate) fn notify_handle(&self) -> &Notify {
        &self.notify
    }

    /// Wait until a request is pending, without consuming it.
    pub async fn requested(&self) {
        loop {
            let notified = self.notify.notified();
            if self.pending() > 0 {
                return;
            }
            notified.await;
        }
    }
}

thread_local! {
    /// The signals whose requests the code running on this thread does not
    /// take: one per [`OnItsOwn`] being polled, the innermost last.
    static ON_ITS_OWN: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Whether the running code is work on its own ([`OnItsOwn`]) left by the
/// drive of the signal `id`.
fn on_its_own(id: u64) -> bool {
    ON_ITS_OWN.with(|ids| ids.borrow().contains(&id))
}

/// Work that is a task of its own in the reference and that nobody cancels
/// with the drive: the inner task of `asyncio.shield`, a branch a fail-fast
/// `asyncio.gather` left running. `Task.cancel()` of the drive's task does
/// not reach such a task, so a cancellable await inside it never consumes a
/// request of the drive's [`CancelSignal`]. Every other signal works inside
/// it as anywhere: `asyncio.wait_for` in such a task cancels what it times.
pub struct OnItsOwn<F> {
    drive: u64,
    inner: Pin<Box<F>>,
}

impl<F> OnItsOwn<F> {
    /// `work`, which takes no request of `drive`, the signal of the drive
    /// that leaves it.
    pub fn new(drive: &CancelSignal, work: F) -> Self {
        Self {
            drive: drive.id,
            inner: Box::pin(work),
        }
    }
}

impl<F: Future> Future for OnItsOwn<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                ON_ITS_OWN.with(|ids| ids.borrow_mut().pop());
            }
        }
        let drive = self.drive;
        ON_ITS_OWN.with(|ids| ids.borrow_mut().push(drive));
        let _back = Back;
        self.inner.as_mut().poll(cx)
    }
}

/// Await `f`, unless the drive is cancelled while `f` is pending.
///
/// `f` is polled first, and a value it has at once is the result even with a
/// request pending (no suspension, no cancellation). Once the await has
/// suspended, a request found when it resumes wins — the value `f` may have
/// by then is dropped, as asyncio throws `CancelledError` into a task that is
/// cancelled after its future completed and before it resumed. Cancelling
/// drops `f`: the cancellation of a native future, complete when the drop
/// returns.
pub async fn cancellable<F: Future>(sig: &CancelSignal, f: F) -> Result<F::Output, Cancelled> {
    let mut f = pin!(f);
    // Created before the first look at the counter: a `Notified` sees every
    // `notify_waiters` made after it was created, polled or not.
    let mut notified = pin!(sig.notify.notified());
    let mut suspended = false;
    poll_fn(|cx| {
        if suspended && sig.try_take() {
            return Poll::Ready(Err(Cancelled));
        }
        if let Poll::Ready(value) = f.as_mut().poll(cx) {
            return Poll::Ready(Ok(value));
        }
        suspended = true;
        loop {
            if sig.try_take() {
                return Poll::Ready(Err(Cancelled));
            }
            if notified.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            notified.set(sig.notify.notified());
        }
    })
    .await
}

/// An operation that can be asked to stop and is then still awaited for how
/// it ended: a task of the host, a native operation that has its own
/// teardown, a timeout over either.
///
/// After [`interrupt`](Self::interrupt) the future keeps being polled to its
/// end; its output says whether it ended cancelled
/// ([`CancelOutcome::is_cancelled`]), returned a value although asked to stop
/// (the cancellation was swallowed) or failed in another way.
pub trait Interruptible: Future
where
    Self::Output: CancelOutcome,
{
    /// Deliver one cancellation to the operation (`task.cancel()` on a host
    /// task, `coro.throw(CancelledError)` on a coroutine the trampoline
    /// steps). Called again for every further request that arrives while it
    /// winds down.
    fn interrupt(self: Pin<&mut Self>);
}

/// Whether the outcome of an [`Interruptible`] is "it was cancelled".
pub trait CancelOutcome {
    /// Whether this outcome means the operation was cancelled.
    fn is_cancelled(&self) -> bool;
}

/// Errors that can say they are a cancellation (a `CancelledError` raised by
/// the host, a [`Cancelled`] of the crate).
pub trait IsCancelled {
    /// Whether this error is a cancellation.
    fn is_cancelled(&self) -> bool;
}

impl IsCancelled for Cancelled {
    fn is_cancelled(&self) -> bool {
        true
    }
}

impl<T, E: IsCancelled> CancelOutcome for Result<T, E> {
    fn is_cancelled(&self) -> bool {
        matches!(self, Err(e) if e.is_cancelled())
    }
}

/// How a native operation run as an [`Interruptible`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settled<T> {
    /// It finished with this value.
    Done(T),
    /// It was cancelled before it finished.
    Cancelled,
}

impl<T> CancelOutcome for Settled<T> {
    fn is_cancelled(&self) -> bool {
        matches!(self, Settled::Cancelled)
    }
}

/// What a [`Native`] that is interrupted asks to stop: an operation of the
/// host it awaits (a call into the host), or a [`Native`] nested in it.
pub trait InterruptLeaf: Send + Sync {
    /// Ask it to stop, once, without waiting.
    fn interrupt_leaf(&self);
}

/// The operations of the host a [`Native`] is waiting on right now.
pub struct NativeScope {
    leaves: crate::exec::lock::LevelLock<Vec<std::sync::Weak<dyn InterruptLeaf>>>,
}

impl NativeScope {
    fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            leaves: crate::exec::lock::LevelLock::new(crate::exec::lock::Level::Cell, Vec::new()),
        })
    }

    fn add(&self, leaf: std::sync::Weak<dyn InterruptLeaf>) {
        self.leaves.with(|leaves| {
            leaves.retain(|l| l.strong_count() > 0);
            if !leaves
                .iter()
                .any(|l| std::ptr::addr_eq(l.as_ptr(), leaf.as_ptr()))
            {
                leaves.push(leaf);
            }
        });
    }

    /// The leaves still alive, taken out: each is asked to stop once.
    fn take_live(&self) -> Vec<std::sync::Arc<dyn InterruptLeaf>> {
        self.leaves
            .with(std::mem::take)
            .into_iter()
            .filter_map(|l| l.upgrade())
            .collect()
    }
}

impl InterruptLeaf for NativeScope {
    fn interrupt_leaf(&self) {
        for leaf in self.take_live() {
            leaf.interrupt_leaf();
        }
    }
}

tokio::task_local! {
    /// The innermost [`Native`] being polled.
    static NATIVE_SCOPE: std::sync::Arc<NativeScope>;
}

/// Register `leaf`, an operation of the host that has just started, with
/// the innermost [`Native`] being polled, if any: interrupting that
/// [`Native`] asks the operation to stop, and the [`Native`] waits for it.
/// The scope keeps `leaf` weakly; whoever started it holds it.
pub fn register_leaf(leaf: std::sync::Weak<dyn InterruptLeaf>) {
    let _ = NATIVE_SCOPE.try_with(|scope| scope.add(leaf));
}

/// A native future as an [`Interruptible`]: interrupting asks every operation
/// of the host it is waiting on to stop and keeps polling it until it ends,
/// as `task.cancel()` throws `CancelledError` into the awaits of a task and
/// the task unwinds on its own; the next poll after its end reports
/// [`Settled::Cancelled`]. A future that waits on no operation of the host is
/// dropped at once (nothing of it runs elsewhere).
pub struct Native<F> {
    inner: Option<Pin<Box<F>>>,
    scope: std::sync::Arc<NativeScope>,
    interrupted: bool,
}

impl<F: Future> Native<F> {
    /// The future `f` as an interruptible operation.
    pub fn new(f: F) -> Self {
        Self {
            inner: Some(Box::pin(f)),
            scope: NativeScope::new(),
            interrupted: false,
        }
    }
}

impl<F: Future> Future for Native<F> {
    type Output = Settled<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let scope = this.scope.clone();
        // A native nested in another is interrupted with it.
        let as_leaf: std::sync::Arc<dyn InterruptLeaf> = scope.clone();
        register_leaf(std::sync::Arc::downgrade(&as_leaf));
        let interrupted = this.interrupted;
        match this.inner.as_mut() {
            None => Poll::Ready(Settled::Cancelled),
            Some(f) => match NATIVE_SCOPE.sync_scope(scope, || f.as_mut().poll(cx)) {
                Poll::Ready(v) => {
                    this.inner = None;
                    Poll::Ready(if interrupted {
                        Settled::Cancelled
                    } else {
                        Settled::Done(v)
                    })
                }
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

impl<F: Future> Interruptible for Native<F> {
    fn interrupt(mut self: Pin<&mut Self>) {
        let live = self.scope.take_live();
        if live.is_empty() {
            self.inner = None;
            return;
        }
        self.interrupted = true;
        for leaf in live {
            leaf.interrupt_leaf();
        }
    }
}

/// Await an [`Interruptible`], cancelling it and waiting for it when the
/// drive is cancelled.
///
/// * the operation ends on its own → `Ok(outcome)`;
/// * a request arrives while it is pending → it is consumed and delivered
///   with [`Interruptible::interrupt`], and the operation is awaited to its
///   end; every further request that arrives meanwhile is delivered the same
///   way. An outcome that is a cancellation gives `Err(Cancelled)`; any other
///   outcome — a value the operation returned although cancelled, or another
///   error it raised while winding down — is `Ok(outcome)`, as asyncio hands
///   it to the awaiting coroutine;
/// * a request found when the await resumes and the operation turns out to
///   have finished already → `Err(Cancelled)` and the outcome is dropped
///   (asyncio's `_must_cancel`: the awaited task was done, the awaiting one
///   not yet resumed).
///
/// A value the operation has at the first poll is the result, as in
/// [`cancellable`].
pub async fn cancellable_task<T>(sig: &CancelSignal, task: T) -> Result<T::Output, Cancelled>
where
    T: Interruptible,
    T::Output: CancelOutcome,
{
    let mut task = pin!(task);
    let mut notified = pin!(sig.notify.notified());
    let mut suspended = false;
    let mut interrupted = false;
    let outcome = poll_fn(|cx| {
        loop {
            let requested = suspended && !interrupted && sig.try_take();
            if let Poll::Ready(out) = task.as_mut().poll(cx) {
                return Poll::Ready(if requested { None } else { Some(out) });
            }
            if requested {
                task.as_mut().interrupt();
                interrupted = true;
            }
            suspended = true;
            let mut delivered = false;
            while sig.try_take() {
                task.as_mut().interrupt();
                interrupted = true;
                delivered = true;
            }
            if delivered || requested {
                // Poll again: interrupting a native operation ends it at once.
                continue;
            }
            if notified.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            notified.set(sig.notify.notified());
        }
    })
    .await;
    match outcome {
        None => Err(Cancelled),
        Some(out) if interrupted && out.is_cancelled() => Err(Cancelled),
        Some(out) => Ok(out),
    }
}

/// Where a future goes that must keep running after the await that started
/// it is gone: `asyncio.shield(ensure_future(…))`, the branches of a
/// fail-fast `gather` that are left to finish on their own. The drive keeps
/// them ([`DriveScope::detach`](crate::ports::DriveScope::detach), which a
/// [`CallCx`](crate::ports::CallCx) hands over to); the crate only hands
/// them over, as work on its own ([`OnItsOwn`]).
pub trait Detach: Send + Sync {
    /// Run `work` to its end, apart from the await that started it.
    fn detach(&self, work: futures::future::BoxFuture<'static, ()>);
}

/// `await asyncio.shield(asyncio.ensure_future(work))`: wait for `work`;
/// when the drive is cancelled meanwhile, the request is consumed, `work` is
/// handed to `detach` and keeps running, and the result is [`Cancelled`].
///
/// `work` is a task of its own from its first poll, as `ensure_future` makes
/// it one: a call into the host it awaits is a task of the host
/// ([`Branch::task`](super::join::Branch::task)), and the drive's
/// cancellation is not for it ([`OnItsOwn`]) - only this await takes it.
///
/// The task `ensure_future` makes has not run when the await begins, so that
/// await always suspends in the reference, and a request already pending is
/// thrown into it: here such a request is taken before `work` is polled,
/// and `work` is handed over to start where it is kept.
pub async fn shield<F>(
    sig: &CancelSignal,
    detach: &dyn Detach,
    work: F,
) -> Result<F::Output, Cancelled>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let mut work = Box::pin(OnItsOwn::new(sig, super::join::Branch::task(work)));
    if sig.try_take() {
        detach.detach(Box::pin(async move {
            work.await;
        }));
        return Err(Cancelled);
    }
    let mut notified = pin!(sig.notify.notified());
    let mut suspended = false;
    let early = poll_fn(|cx| {
        if suspended && sig.try_take() {
            return Poll::Ready(None);
        }
        if let Poll::Ready(v) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(v));
        }
        suspended = true;
        loop {
            if sig.try_take() {
                return Poll::Ready(None);
            }
            if notified.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            notified.set(sig.notify.notified());
        }
    })
    .await;
    match early {
        Some(v) => Ok(v),
        None => {
            // The shielded work goes on; a value it already has is kept by
            // it, as the inner future of `asyncio.shield` keeps its result.
            detach.detach(Box::pin(async move {
                work.await;
            }));
            Err(Cancelled)
        }
    }
}
