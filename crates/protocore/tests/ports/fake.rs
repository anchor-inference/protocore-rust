// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Test doubles shared by the `exec_*` tests: a task of a pretend host that
//! can be told how to react to a cancellation, a drop probe, manual polling.

#![allow(dead_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use futures::future::BoxFuture;
use futures::task::noop_waker;
use protocore::exec::cancel::Interruptible;
use protocore::ports::{PortError, Raised};

/// Poll `f` once.
pub fn poll_once<F: Future + Unpin>(f: &mut F) -> Poll<F::Output> {
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    Pin::new(f).poll(&mut cx)
}

/// Sets its flag when dropped.
pub struct DropProbe(pub Arc<AtomicBool>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A future that never completes and says when it was dropped.
pub fn pending_with_probe() -> (impl Future<Output = i32> + Send + Unpin, Arc<AtomicBool>) {
    let dropped = Arc::new(AtomicBool::new(false));
    let probe = DropProbe(dropped.clone());
    let fut = Box::pin(async move {
        let _probe = probe;
        futures::future::pending::<i32>().await
    });
    (fut, dropped)
}

/// What a host task does when it is cancelled.
#[derive(Clone, Copy, Debug)]
pub enum OnCancel {
    /// Lets the `CancelledError` through.
    Raise,
    /// Catches it and returns this value.
    Swallow(i32),
    /// Raises a `RuntimeError` from its `finally`.
    RaiseOther,
}

/// What the test sees of a host task.
#[derive(Default)]
pub struct Seen {
    pub interrupts: AtomicUsize,
    pub finally_ran: AtomicBool,
}

/// A task of a pretend host: completes with its value once `finish` is
/// set; when interrupted it first runs a teardown (a future that may take
/// time), then ends according to [`OnCancel`].
pub struct HostTask {
    value: Option<i32>,
    finish: Arc<AtomicBool>,
    on_cancel: OnCancel,
    teardown: Option<BoxFuture<'static, ()>>,
    interrupted: bool,
    pub seen: Arc<Seen>,
}

impl HostTask {
    pub fn new(value: i32, on_cancel: OnCancel) -> (Self, Arc<AtomicBool>, Arc<Seen>) {
        Self::with_teardown(value, on_cancel, Box::pin(async {}))
    }

    pub fn with_teardown(
        value: i32,
        on_cancel: OnCancel,
        teardown: BoxFuture<'static, ()>,
    ) -> (Self, Arc<AtomicBool>, Arc<Seen>) {
        let finish = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Seen::default());
        (
            Self {
                value: Some(value),
                finish: finish.clone(),
                on_cancel,
                teardown: Some(teardown),
                interrupted: false,
                seen: seen.clone(),
            },
            finish,
            seen,
        )
    }
}

impl Future for HostTask {
    type Output = Result<i32, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.interrupted {
            if let Some(teardown) = self.teardown.as_mut() {
                if teardown.as_mut().poll(cx).is_pending() {
                    return Poll::Pending;
                }
                self.teardown = None;
                self.seen.finally_ran.store(true, Ordering::SeqCst);
            }
            return Poll::Ready(match self.on_cancel {
                OnCancel::Raise => Err(PortError::cancelled()),
                OnCancel::Swallow(v) => Ok(v),
                OnCancel::RaiseOther => Err(PortError::Exception(Raised::new(
                    [
                        "builtins.RuntimeError",
                        "builtins.Exception",
                        "builtins.BaseException",
                    ],
                    "teardown failed",
                ))),
            });
        }
        if self.finish.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(self.value.take().expect("polled after completion")));
        }
        // The tests poll by hand after every step; no waker is needed.
        let _ = cx;
        Poll::Pending
    }
}

impl Interruptible for HostTask {
    fn interrupt(mut self: Pin<&mut Self>) {
        self.seen.interrupts.fetch_add(1, Ordering::SeqCst);
        self.interrupted = true;
    }
}
