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
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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
    /// The registered wake is a turn's own ([`super::turn_task`]): it never
    /// waits on the runtime's scheduler and is made right where the answer
    /// is sent.
    direct: AtomicBool,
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
        direct: AtomicBool::new(false),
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
        shared.wake();
        Ok(())
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        if let Some(shared) = self.0.take() {
            shared.closed.store(true, Ordering::Release);
            shared.wake();
        }
    }
}

impl<T> Receiver<T> {
    /// The answer, if it is there already; never registers a wake.
    pub(crate) fn try_recv(&self) -> Option<Result<T, RecvError>> {
        self.take()
    }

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
        self.0
            .direct
            .store(super::turn_task::in_turn_poll(), Ordering::Release);
        self.0.waker.register(cx.waker());
        match self.take() {
            Some(out) => Poll::Ready(out),
            None => Poll::Pending,
        }
    }
}

impl<T> Shared<T> {
    fn wake(&self) {
        let Some(waker) = self.waker.take() else {
            return;
        };
        if self.direct.load(Ordering::Acquire) {
            waker.wake();
        } else {
            relay(waker);
        }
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
    /// The process the queue and `armed` belong to (0 before the first use).
    pid: AtomicU32,
}

static RELAY: Relay = Relay {
    queue: SegQueue::new(),
    armed: AtomicBool::new(false),
    pid: AtomicU32::new(0),
};

/// The relay thread of this process, started at the first use and again in
/// a child of `fork()` (the parent's thread did not survive the fork);
/// `None` when there is none yet, and the job is run by the caller then.
fn relay_thread() -> Option<Arc<Thread>> {
    static THREAD: ArcSwapOption<(u32, Arc<Thread>)> = ArcSwapOption::const_empty();
    let pid = std::process::id();
    if let Some(found) = THREAD.load().as_ref()
        && found.0 == pid
    {
        return Some(found.1.clone());
    }
    // One caller of the process takes the relay over; any other caller
    // meanwhile runs its job itself (no initialiser that blocks).
    let owner = RELAY.pid.load(Ordering::Acquire);
    if owner == pid
        || RELAY
            .pid
            .compare_exchange(owner, pid, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return None;
    }
    if owner != 0 {
        after_fork();
    }
    let handle = std::thread::Builder::new()
        .name("protocore-wake".into())
        .spawn(run_relay)
        .ok();
    let Some(handle) = handle else {
        // Let a later caller try again.
        RELAY.pid.store(owner, Ordering::Release);
        return None;
    };
    let thread = Arc::new(handle.thread().clone());
    THREAD.store(Some(Arc::new((pid, thread.clone()))));
    Some(thread)
}

/// What a child of `fork()` inherits from the parent's relay and must not
/// keep. The parent's relay may have been armed by a job it had not taken
/// yet: kept armed, the child's relay would never be unparked and every
/// wake of the child would wait for it forever. The jobs still queued wake
/// tasks of the parent's runtime, whose threads are not in this process:
/// they are forgotten, not run or dropped (a drop could touch that
/// runtime's state).
fn after_fork() {
    while let Some(job) = RELAY.queue.pop() {
        std::mem::forget(job);
    }
    RELAY.armed.store(false, Ordering::Release);
    #[cfg(feature = "rt-testing")]
    HELD.store(false, Ordering::Release);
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

/// The relay's flags and the jobs it has not run, for `_bridge_state()`.
#[cfg(feature = "rt-testing")]
pub(crate) fn describe() -> String {
    format!(
        "relay armed={} held={} jobs={} pid={}",
        RELAY.armed.load(Ordering::SeqCst),
        HELD.load(Ordering::SeqCst),
        RELAY.queue.len(),
        RELAY.pid.load(Ordering::SeqCst),
    )
}

/// The pid the job queued by [`_arm_wake_relay`] ran in (0: not yet).
#[cfg(feature = "rt-testing")]
static ARMED_JOB_RAN_IN: AtomicU32 = AtomicU32::new(0);

/// Leave the relay as a `fork()` may catch it (for the bridge's tests): a
/// job queued and the relay armed, but not unparked yet. `_hold_wake_relay
/// (False)` unparks it. Returns the pid the previous such job ran in.
#[cfg(feature = "rt-testing")]
#[pyo3::pyfunction]
pub(crate) fn _arm_wake_relay() -> u32 {
    let _ = relay_thread();
    RELAY.queue.push(Box::new(|| {
        ARMED_JOB_RAN_IN.store(std::process::id(), Ordering::Release);
    }));
    RELAY.armed.store(true, Ordering::Release);
    ARMED_JOB_RAN_IN.swap(0, Ordering::AcqRel)
}

/// The pid the job of [`_arm_wake_relay`] ran in, 0 when it has not run.
#[cfg(feature = "rt-testing")]
#[pyo3::pyfunction]
pub(crate) fn _armed_job_ran_in() -> u32 {
    ARMED_JOB_RAN_IN.load(Ordering::Acquire)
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
