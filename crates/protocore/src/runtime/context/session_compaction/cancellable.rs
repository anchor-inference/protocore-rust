// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An async body that awaits calls of the host, as an [`Interruptible`].
//!
//! Dropping such a body would drop a live call of the host. A cancel request
//! (`interrupt`) is delivered instead to the body's own cancellable awaits
//! through a signal of its own; they interrupt the host's call, wait for it
//! to end, and the body ends with the cancellation.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use crate::exec::cancel::{
    CancelOutcome, CancelSignal, Cancelled, Interruptible, cancellable_task,
};

/// The body of an interruptible async call.
pub(super) struct Cancellable<'a, T, E> {
    sig: Arc<CancelSignal>,
    work: Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>,
}

impl<'a, T, E> Cancellable<'a, T, E> {
    /// A body made from its signal: `make` gets the signal the body's
    /// cancellable awaits stand on.
    pub(super) fn new<F, Fut>(make: F) -> Self
    where
        F: FnOnce(Arc<CancelSignal>) -> Fut,
        Fut: Future<Output = Result<T, E>> + Send + 'a,
    {
        let sig = Arc::new(CancelSignal::new());
        let work = Box::pin(make(sig.clone()));
        Self { sig, work }
    }
}

impl<T, E> Future for Cancellable<'_, T, E> {
    type Output = Result<T, E>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.work.as_mut().poll(cx)
    }
}

impl<T, E> Interruptible for Cancellable<'_, T, E>
where
    Result<T, E>: CancelOutcome,
{
    fn interrupt(self: Pin<&mut Self>) {
        self.sig.request();
    }
}

/// Await a call of the host on `sig`: a cancel request interrupts it and
/// waits for it to end. `Err(Cancelled)` when it ended cancelled.
pub(super) async fn await_call<T: Interruptible>(
    sig: &CancelSignal,
    call: T,
) -> Result<T::Output, Cancelled>
where
    T::Output: CancelOutcome,
{
    cancellable_task(sig, call).await
}
