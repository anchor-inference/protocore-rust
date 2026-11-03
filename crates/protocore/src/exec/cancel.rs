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

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU32, Ordering};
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
#[derive(Debug, Default)]
pub struct CancelSignal {
    requested: AtomicU32,
    notify: Notify,
}

impl CancelSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the drive to cancel: one more request for the next cancellable
    /// await to consume.
    pub fn request(&self) {
        self.requested.fetch_add(1, Ordering::AcqRel);
        self.notify.notify_waiters();
    }

    /// How many requests have not been delivered yet.
    pub fn pending(&self) -> u32 {
        self.requested.load(Ordering::Acquire)
    }

    /// Deliver one request: `true` and one fewer pending when there was one.
    pub fn try_take(&self) -> bool {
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
    fn is_cancelled(&self) -> bool;
}

/// Errors that can say they are a cancellation (a `CancelledError` raised by
/// the host, a [`Cancelled`] of the crate).
pub trait IsCancelled {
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
    Done(T),
    Cancelled,
}

impl<T> CancelOutcome for Settled<T> {
    fn is_cancelled(&self) -> bool {
        matches!(self, Settled::Cancelled)
    }
}

/// A native future as an [`Interruptible`]: interrupting drops it, and the
/// next poll reports [`Settled::Cancelled`].
pub struct Native<F> {
    inner: Option<Pin<Box<F>>>,
}

impl<F: Future> Native<F> {
    pub fn new(f: F) -> Self {
        Self {
            inner: Some(Box::pin(f)),
        }
    }
}

impl<F: Future> Future for Native<F> {
    type Output = Settled<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.inner.as_mut() {
            None => Poll::Ready(Settled::Cancelled),
            Some(f) => match f.as_mut().poll(cx) {
                Poll::Ready(v) => {
                    self.inner = None;
                    Poll::Ready(Settled::Done(v))
                }
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

impl<F: Future> Interruptible for Native<F> {
    fn interrupt(mut self: Pin<&mut Self>) {
        self.inner = None;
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
/// fail-fast `gather` that are left to finish on their own. The engine keeps
/// them (a `JoinSet` of detached work); the crate only hands them over.
pub trait Detach: Send + Sync {
    fn detach(&self, work: futures::future::BoxFuture<'static, ()>);
}

/// `await asyncio.shield(fut)`: wait for `work`; when the drive is cancelled
/// meanwhile, the request is consumed, `work` is handed to `detach` and keeps
/// running, and the result is [`Cancelled`].
pub async fn shield<F>(
    sig: &CancelSignal,
    detach: &dyn Detach,
    work: F,
) -> Result<F::Output, Cancelled>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let mut work = Box::pin(work);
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
