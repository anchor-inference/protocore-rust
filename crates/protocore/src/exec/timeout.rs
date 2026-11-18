// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `asyncio.wait_for` / `asyncio.timeout` of Python 3.12: when the time is up
//! the operation is **cancelled and awaited**, and only then does the wait
//! fail with [`Elapsed`] (`TimeoutError`).
//!
//! * [`timeout`] — a native future: cancelling is dropping it, which is
//!   complete when the drop returns.
//! * [`timeout_task`] — an [`Interruptible`] (a task of the host): it is
//!   interrupted and awaited to its end. If it swallowed the cancellation and
//!   returned a value, the value is returned, as `wait_for` does in 3.12; if it
//!   ended with another error, that error is the outcome.
//!
//! A cancellation of the drive while a [`timeout_task`] waits is forwarded to
//! the operation and is *not* turned into [`Elapsed`] even when the time ran
//! out as well — `asyncio.timeout` raises `TimeoutError` only for its own
//! cancellation.

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::future::BoxFuture;

use super::cancel::{CancelOutcome, Interruptible};
use super::clock::Timer;

/// The time was up: `TimeoutError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("timed out")]
pub struct Elapsed;

/// `await asyncio.wait_for(f, delay)` for a native future.
///
/// `f` is polled before the deadline is looked at, so an operation that is
/// ready when the time runs out wins. A zero delay does not poll `f` at all
/// (3.12 cancels the not yet started task and raises `TimeoutError`).
pub async fn timeout<F: Future>(
    timer: &dyn Timer,
    delay: Duration,
    f: F,
) -> Result<F::Output, Elapsed> {
    if delay.is_zero() {
        return Err(Elapsed);
    }
    let mut f = pin!(f);
    let mut deadline = timer.sleep_until(timer.now().saturating_add(delay));
    poll_fn(|cx| {
        if let Poll::Ready(v) = f.as_mut().poll(cx) {
            return Poll::Ready(Ok(v));
        }
        match deadline.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(Elapsed)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

/// How a [`timeout_task`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Timed<O> {
    /// The operation ended — on its own, or by a cancellation that was not
    /// the timeout's (then the outcome is a cancellation), or with a value
    /// although the timeout cancelled it.
    Done(O),
    /// The time was up and the operation ended cancelled.
    Elapsed,
}

impl<O> Timed<O> {
    /// The output, or the timeout's error when it elapsed.
    pub fn into_result(self) -> Result<O, Elapsed> {
        match self {
            Timed::Done(o) => Ok(o),
            Timed::Elapsed => Err(Elapsed),
        }
    }
}

impl<O: CancelOutcome> CancelOutcome for Timed<O> {
    fn is_cancelled(&self) -> bool {
        matches!(self, Timed::Done(o) if o.is_cancelled())
    }
}

/// `asyncio.wait_for(task, delay)` over an [`Interruptible`]. Itself
/// interruptible, so a drive's [`cancellable_task`](super::cancel::cancellable_task)
/// can wrap it.
pub fn timeout_task<T>(timer: &dyn Timer, delay: Duration, task: T) -> TimeoutTask<T>
where
    T: Interruptible,
    T::Output: CancelOutcome,
{
    let zero = delay.is_zero();
    TimeoutTask {
        task: Box::pin(task),
        deadline: (!zero).then(|| timer.sleep_until(timer.now().saturating_add(delay))),
        expired: zero,
        expiry_delivered: false,
        external: false,
    }
}

/// The future of [`timeout_task`].
pub struct TimeoutTask<T> {
    task: Pin<Box<T>>,
    deadline: Option<BoxFuture<'static, ()>>,
    expired: bool,
    expiry_delivered: bool,
    external: bool,
}

impl<T> Future for TimeoutTask<T>
where
    T: Interruptible,
    T::Output: CancelOutcome,
{
    type Output = Timed<T::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        loop {
            if this.expired && !this.expiry_delivered {
                this.expiry_delivered = true;
                this.task.as_mut().interrupt();
            }
            if let Poll::Ready(out) = this.task.as_mut().poll(cx) {
                if this.expired && !this.external && out.is_cancelled() {
                    return Poll::Ready(Timed::Elapsed);
                }
                return Poll::Ready(Timed::Done(out));
            }
            match this.deadline.as_mut() {
                Some(deadline) if !this.expired => {
                    if deadline.as_mut().poll(cx).is_ready() {
                        this.expired = true;
                        continue;
                    }
                    return Poll::Pending;
                }
                _ => return Poll::Pending,
            }
        }
    }
}

impl<T> Interruptible for TimeoutTask<T>
where
    T: Interruptible,
    T::Output: CancelOutcome,
{
    fn interrupt(self: Pin<&mut Self>) {
        let this = self.get_mut();
        this.external = true;
        this.task.as_mut().interrupt();
    }
}
