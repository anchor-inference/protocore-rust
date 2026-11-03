// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A one-shot answer from the loop's thread to a turn on the runtime, handed
//! over without the loop's thread ever waiting on a lock.
//!
//! Waking a task of the runtime from a thread that is not one of its workers
//! schedules it remotely: tokio pushes it onto the injection queue and
//! unparks an idle worker, under the scheduler's mutexes. A worker that holds
//! one of them while the kernel preempts it - a loaded machine - makes the
//! waking thread sleep on the mutex for a time slice, and when that thread is
//! the loop's, every task of the host waits with it (milliseconds inside one
//! step of the consumer). So the answer is stored lock-free here, and the
//! wake of the task that waits for it is passed to one relay thread of the
//! process (a lock-free queue and `Thread::unpark`), which then schedules the
//! task and is the one that may wait on the scheduler. On a worker of the
//! runtime the wake is made right there. The spawn of a turn goes through
//! the relay the same way ([`off_loop`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::thread::Thread;

use arc_swap::ArcSwapOption;
use crossbeam_queue::{ArrayQueue, SegQueue};
use futures::task::AtomicWaker;

use super::runtime::on_runtime_thread;

/// The sending side dropped without sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecvError;

struct Shared<T> {
    value: ArrayQueue<T>,
    waker: AtomicWaker,
    closed: AtomicBool,
}

/// The side the loop's thread answers with.
pub(crate) struct Sender<T>(Option<Arc<Shared<T>>>);

/// The side the turn awaits.
pub(crate) struct Receiver<T>(Arc<Shared<T>>);

/// A fresh one-shot handoff.
pub(crate) fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let shared = Arc::new(Shared {
        value: ArrayQueue::new(1),
        waker: AtomicWaker::new(),
        closed: AtomicBool::new(false),
    });
    (Sender(Some(shared.clone())), Receiver(shared))
}

impl<T> Sender<T> {
    /// Hand `value` over and wake the receiver; the value back when the
    /// receiver is gone.
    pub(crate) fn send(mut self, value: T) -> Result<(), T> {
        let shared = self.0.take().expect("a sender sends once");
        if Arc::strong_count(&shared) == 1 {
            return Err(value);
        }
        shared.value.push(value)?;
        wake(&shared.waker);
        Ok(())
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        if let Some(shared) = self.0.take() {
            shared.closed.store(true, Ordering::Release);
            wake(&shared.waker);
        }
    }
}

impl<T> Receiver<T> {
    fn take(&self) -> Option<Result<T, RecvError>> {
        if let Some(value) = self.0.value.pop() {
            return Some(Ok(value));
        }
        if self.0.closed.load(Ordering::Acquire) {
            // A value pushed before the close is still there.
            return Some(self.0.value.pop().ok_or(RecvError));
        }
        None
    }
}

impl<T> Future for Receiver<T> {
    type Output = Result<T, RecvError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(out) = self.take() {
            return Poll::Ready(out);
        }
        self.0.waker.register(cx.waker());
        match self.take() {
            Some(out) => Poll::Ready(out),
            None => Poll::Pending,
        }
    }
}

fn wake(waker: &AtomicWaker) {
    if let Some(waker) = waker.take() {
        relay(waker);
    }
}

/// Wake `waker`: here on a worker of the runtime, through the relay thread
/// anywhere else.
pub(crate) fn relay(waker: Waker) {
    if on_runtime_thread() {
        waker.wake();
        return;
    }
    off_loop(Box::new(move || waker.wake()));
}

/// Something the relay thread does for a thread that must not wait on the
/// runtime's scheduler.
pub(crate) type Job = Box<dyn FnOnce() + Send>;

/// Run `job` on the relay thread (right here when there is none).
pub(crate) fn off_loop(job: Job) {
    match relay_thread() {
        Some(thread) => {
            RELAY.queue.push(job);
            if !RELAY.armed.swap(true, Ordering::AcqRel) {
                thread.unpark();
            }
        }
        None => job(),
    }
}

struct Relay {
    queue: SegQueue<Job>,
    armed: AtomicBool,
}

static RELAY: Relay = Relay {
    queue: SegQueue::new(),
    armed: AtomicBool::new(false),
};

/// The relay thread of this process, started at the first use and again in
/// a child of `fork()` (the parent's thread did not survive the fork);
/// `None` when it cannot be started, and the wake is made by the caller then.
fn relay_thread() -> Option<Arc<Thread>> {
    static THREAD: ArcSwapOption<(u32, Arc<Thread>)> = ArcSwapOption::const_empty();
    let pid = std::process::id();
    if let Some(found) = THREAD.load().as_ref()
        && found.0 == pid
    {
        return Some(found.1.clone());
    }
    // No initialiser that blocks: two first callers may both start a thread;
    // the one not stored drains the queue only when it wakes spuriously.
    let handle = std::thread::Builder::new()
        .name("protocore-wake".into())
        .spawn(run_relay)
        .ok()?;
    let thread = Arc::new(handle.thread().clone());
    THREAD.store(Some(Arc::new((pid, thread.clone()))));
    Some(thread)
}

/// Start the relay thread now (at import), so that no step of the loop
/// pays for making it.
pub(crate) fn start() {
    let _ = relay_thread();
}

/// Hold the relay (for the bridge's tests): while held, nothing it relays
/// happens, so a test sees that the loop's thread made no wake itself.
#[cfg(feature = "rt-testing")]
static HELD: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "rt-testing")]
#[pyo3::pyfunction]
pub(crate) fn _hold_wake_relay(held: bool) {
    HELD.store(held, Ordering::Release);
    if !held && let Some(thread) = relay_thread() {
        thread.unpark();
    }
}

fn run_relay() {
    loop {
        std::thread::park();
        #[cfg(feature = "rt-testing")]
        if HELD.load(Ordering::Acquire) {
            continue;
        }
        // Disarmed before the queue is drained: a wake pushed meanwhile
        // unparks again, and the next park returns at once. A swap, so that
        // the wakes pushed before a sender found the relay armed are seen
        // by the drain below.
        RELAY.armed.swap(false, Ordering::AcqRel);
        while let Some(job) = RELAY.queue.pop() {
            // A job that panics (a runtime that failed to spawn) must not
            // take the relay down with it.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        }
    }
}
