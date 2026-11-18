// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where the callbacks of a call run, and how a cancellation reaches them.
//!
//! The reference awaits its callbacks (the image loader, the observers, the
//! spend admission) in the task that awaits the provider, so a cancellation of
//! that task is thrown into the callback's own `await`, its `finally` runs,
//! and only then does the provider's own `finally` (the release of a
//! reservation) run. A [`Host`] is that task for one call: the drive the call
//! belongs to, and the counter of cancellation requests the call has not
//! consumed yet.
//!
//! * Every wait of the provider is one of two kinds. [`Host::call`] awaits a
//!   callback; a request lands in the callback, which is cancelled and awaited
//!   to its end (a value it returns after swallowing the cancellation is its
//!   outcome, as in asyncio). [`Host::guarded`] awaits native work (a request
//!   on the network); a request drops it.
//! * [`run`] makes the [`PortFuture`] of a call. Its `interrupt` only counts a
//!   request: the work is never dropped from the outside, so the code after a
//!   cancelled wait (the provider's `finally`) runs, and runs its callbacks.
//!
//! A [`Host`] without a drive ([`Host::none`]) is for a Rust caller: its
//! callbacks are Rust closures and nothing interrupts it.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll};

use protocore::exec::cancel::{Interruptible, IsCancelled};
use protocore::ports::drive::DriveScope;
use protocore::ports::{PortError, PortFuture};

/// Cancellation requests of one call that nothing has consumed yet.
#[derive(Debug, Default)]
struct Requests(AtomicU32);

impl Requests {
    fn add(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }

    fn take(&self) -> bool {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok()
    }
}

/// The task a call's callbacks run in.
#[derive(Clone, Default)]
pub struct Host {
    scope: Option<Arc<dyn DriveScope>>,
    requests: Arc<Requests>,
    detached: bool,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("drive", &self.scope.is_some())
            .finish()
    }
}

impl Host {
    /// A caller that is not a drive: callbacks are Rust closures.
    pub fn none() -> Self {
        Self::default()
    }

    /// The drive the call belongs to, if any; a callback of the host reaches
    /// the host's loop through it.
    pub fn scope(&self) -> Option<&Arc<dyn DriveScope>> {
        self.scope.as_ref()
    }

    /// A callback of the same drive that is not part of this call's waits (the
    /// release of a dropped stream).
    pub fn detached(&self) -> Self {
        Self {
            scope: self.scope.clone(),
            requests: Arc::default(),
            detached: true,
        }
    }

    /// Whether this host was made by [`Host::detached`]: its drive may have
    /// ended already, and nobody consumes it any more, so a callback of the
    /// host is made on the host's loop as a task of its own.
    pub fn is_detached(&self) -> bool {
        self.detached
    }

    /// Await a callback. A cancellation request of the call interrupts it
    /// and waits for it to end.
    pub async fn call<T, E: IsCancelled>(
        &self,
        mut callback: Pin<Box<dyn Interruptible<Output = Result<T, E>> + Send + '_>>,
    ) -> Result<T, E> {
        poll_fn(|cx| {
            loop {
                if let Poll::Ready(out) = callback.as_mut().poll(cx) {
                    return Poll::Ready(out);
                }
                if !self.requests.take() {
                    return Poll::Pending;
                }
                callback.as_mut().interrupt();
            }
        })
        .await
    }

    /// [`Host::call`] under a deadline (`asyncio.timeout`): when it passes the
    /// callback is cancelled and awaited to its end, and the wait is over as
    /// [`Waited::Expired`] unless the callback finished with a value anyway.
    pub async fn call_until<T, E: IsCancelled>(
        &self,
        mut callback: Pin<Box<dyn Interruptible<Output = Result<T, E>> + Send + '_>>,
        deadline: Option<tokio::time::Instant>,
    ) -> Waited<Result<T, E>> {
        let sleep = deadline.map(tokio::time::sleep_until);
        let mut sleep = std::pin::pin!(sleep);
        let mut fired = false;
        poll_fn(|cx| {
            loop {
                if let Poll::Ready(out) = callback.as_mut().poll(cx) {
                    return Poll::Ready(match out {
                        Err(error) if fired && error.is_cancelled() => Waited::Expired,
                        other => Waited::Done(other),
                    });
                }
                if !fired
                    && let Some(timer) = sleep.as_mut().as_pin_mut()
                    && timer.poll(cx).is_ready()
                {
                    fired = true;
                    callback.as_mut().interrupt();
                    continue;
                }
                if self.requests.take() {
                    callback.as_mut().interrupt();
                    continue;
                }
                return Poll::Pending;
            }
        })
        .await
    }

    /// Await native work. A cancellation request of the call drops it and
    /// ends the wait with `CancelledError`.
    pub async fn guarded<F: Future>(&self, work: F) -> Result<F::Output, PortError> {
        let mut work = std::pin::pin!(work);
        poll_fn(|cx| {
            if let Poll::Ready(out) = work.as_mut().poll(cx) {
                return Poll::Ready(Ok(out));
            }
            if self.requests.take() {
                return Poll::Ready(Err(PortError::cancelled()));
            }
            Poll::Pending
        })
        .await
    }
}

/// How a wait under a deadline ended.
#[derive(Debug)]
#[non_exhaustive]
pub enum Waited<T> {
    /// The future finished with this value before the deadline.
    Done(T),
    /// The deadline passed first.
    Expired,
}

/// The future of one call, made by [`run`].
pub struct Call<'a, T, E> {
    work: Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>,
    requests: Arc<Requests>,
}

impl<T, E> Future for Call<'_, T, E> {
    type Output = Result<T, E>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.work.as_mut().poll(cx)
    }
}

impl<T, E: IsCancelled> Interruptible for Call<'_, T, E> {
    fn interrupt(self: Pin<&mut Self>) {
        self.requests.add();
    }
}

/// The future of a call made for `scope` (`None` for a Rust host): `work`
/// gets the call's [`Host`] and awaits its waits through it. Its error type
/// is the caller's own (a `PortError`, or what a binding turns one into).
pub fn call<'a, T, E, F, Fut>(scope: Option<Arc<dyn DriveScope>>, work: F) -> Call<'a, T, E>
where
    T: 'a,
    E: IsCancelled + 'a,
    F: FnOnce(Host) -> Fut,
    Fut: Future<Output = Result<T, E>> + Send + 'a,
{
    let host = Host {
        scope,
        requests: Arc::default(),
        detached: false,
    };
    let requests = Arc::clone(&host.requests);
    Call {
        work: Box::pin(work(host)),
        requests,
    }
}

/// The [`PortFuture`] of a call made for `scope`: [`call`] with a `PortError`.
pub fn run<'a, T, F, Fut>(scope: Option<Arc<dyn DriveScope>>, work: F) -> PortFuture<'a, T>
where
    T: 'a,
    F: FnOnce(Host) -> Fut,
    Fut: Future<Output = Result<T, PortError>> + Send + 'a,
{
    Box::pin(call(scope, work))
}

/// A callback written in Rust: `work` run as a call that a cancellation
/// request ends at once with `CancelledError` (the future is dropped, as a
/// coroutine that took the cancellation is).
pub fn callback<'a, T, E, F>(
    work: F,
) -> Pin<Box<dyn Interruptible<Output = Result<T, E>> + Send + 'a>>
where
    T: 'a,
    E: IsCancelled + From<PortError> + 'a,
    F: Future<Output = Result<T, E>> + Send + 'a,
{
    type Work<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

    struct Callback<'a, T, E> {
        work: Option<Work<'a, T, E>>,
    }
    impl<T, E: From<PortError>> Future for Callback<'_, T, E> {
        type Output = Result<T, E>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            match self.work.as_mut() {
                None => Poll::Ready(Err(E::from(PortError::cancelled()))),
                Some(work) => work.as_mut().poll(cx),
            }
        }
    }
    impl<T, E: IsCancelled + From<PortError>> Interruptible for Callback<'_, T, E> {
        fn interrupt(mut self: Pin<&mut Self>) {
            self.work = None;
        }
    }
    Box::pin(Callback {
        work: Some(Box::pin(work)),
    })
}
