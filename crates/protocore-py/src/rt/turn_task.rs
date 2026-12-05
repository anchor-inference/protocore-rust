// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Who polls a turn: the task that consumes it while it is in a step of its
//! own, a task of the runtime the rest of the time.
//!
//! A turn is one future. While the consumer's task is inside
//! `turn.next()` it holds the loop's thread and the GIL anyway, so it polls
//! the future itself, right there ([`TurnTask::poll_inline`]): an event the
//! turn emits is the value of that very step, a sync method of a port is a
//! plain call, and no thread is woken for either. This is the body of the
//! reference's async generator running in the task that iterates it, with
//! the same lockstep: the turn stops at its `emit` until the consumer asks
//! for the next event.
//!
//! Whenever the consumer is not in a step - it took an event and went on
//! with its own code, it is suspended on a future of the host a coroutine
//! it steps waits on, it sleeps on the turn, it spent its step's budget,
//! it closed or dropped the stream - the future belongs to the runner, one
//! task of the runtime per turn made the first time it is needed. Whatever
//! wakes the turn then (a timer, a task of the host that ended, an answer)
//! is polled on a worker, which asks the consumer through the drive's queue
//! of requests and wakes the loop, as every turn did before the consumer
//! could poll. So the branches of a gather go on while the consumer waits
//! in the host, a tool's timeout fires while the tool hangs, and a turn
//! nobody consumes any more still runs its `finally` part.
//!
//! One waker serves both: a wake marks the turn notified and, when the
//! runner owns it, wakes the runner. The consumer in a step looks at the
//! mark itself. The two never poll at once ([`POLLING`]); a wake that comes
//! during a poll makes whoever owns the turn poll again.
//!
//! A poll made here cannot be interrupted, so the consumer holds the loop
//! for as long as the longest stretch of native work between two requests
//! of the turn. A turn whose history is long enough for such a stretch to
//! matter ([`inline_max_history`]) is never polled by the consumer: it runs
//! on the runtime from its first poll to its last. So is a turn launched on
//! a thread with less stack left than a turn's native work is measured
//! against ([`stack_for_inline`]): a host thread started with a small
//! `threading.stack_size()` has it run on a worker of the runtime.

use std::cell::Cell;
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::task::{Context, Poll};

use futures::future::BoxFuture;
use futures::task::{ArcWake, AtomicWaker, waker_ref};
use protocore::exec::lock::{Level, LevelLock};

use super::handoff;
use super::loop_queue::QueueCore;
use super::runtime::on_runtime_thread;

/// The history length from which a turn is polled on the runtime only.
pub(crate) const INLINE_MAX_HISTORY_ENV: &str = "PROTOCORE_RT_INLINE_MAX_HISTORY";
/// The default of [`INLINE_MAX_HISTORY_ENV`]. The longest stretch of native
/// work of a turn still grows with its history (the first fold of the
/// facts kept with a history, the request's view): measured on the release
/// wheel, the longest hold of the loop by a turn its consumer polls is
/// about 0.5 ms + 0.25 us a message - 1.1 ms (worst sample 1.6) at 3 000
/// messages, 1.8 ms (2.0) at 5 000, 3 ms (3.9) at 10 000. Below this many
/// messages it stays inside the two milliseconds the loop may be held for
/// with a quarter to spare.
pub(crate) const DEFAULT_INLINE_MAX_HISTORY: u64 = 3072;

/// Whether the calling thread has the stack a consumer polls a turn with:
/// at least [`protocore::exec::stack::RED_ZONE`] left (a thread whose stack
/// cannot be measured has it). A turn's native work copies, compares, dumps
/// and drops documents whose depth a model or a snapshot chose, and the
/// crate measures that work against the room a worker of the runtime has;
/// a host thread with less (`threading.stack_size(256 * 1024)`) leaves the
/// turn to a worker instead of polling it.
pub(crate) fn stack_for_inline() -> bool {
    protocore::exec::stack::remaining().is_none_or(|left| left >= protocore::exec::stack::RED_ZONE)
}

/// Somebody is polling the turn.
const POLLING: u8 = 1;
/// The turn was woken since its last poll began.
const NOTIFIED: u8 = 2;
/// The turn's future ended and was dropped.
const FINISHED: u8 = 4;

/// The history length from which the consumer does not poll a turn (0:
/// never polls one), read once.
pub(crate) fn inline_max_history() -> u64 {
    static LIMIT: OnceLock<u64> = OnceLock::new();
    #[cfg(feature = "rt-testing")]
    {
        let forced = FORCED_LIMIT.load(Ordering::Relaxed);
        if forced != u64::MAX {
            return forced;
        }
    }
    if let Some(limit) = LIMIT.get() {
        return *limit;
    }
    // Two threads may read the variable at once; both read the same value.
    let read = match std::env::var(INLINE_MAX_HISTORY_ENV) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u64>()
            .unwrap_or(DEFAULT_INLINE_MAX_HISTORY),
        _ => DEFAULT_INLINE_MAX_HISTORY,
    };
    let _ = LIMIT.set(read);
    read
}

/// The limit a test put in place of the configured one (`u64::MAX`: none).
#[cfg(feature = "rt-testing")]
pub(crate) static FORCED_LIMIT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Turns the consumer polled at least once, and turns that ran on the
/// runtime only.
pub(crate) static INLINE_TURNS: AtomicU64 = AtomicU64::new(0);
pub(crate) static REMOTE_TURNS: AtomicU64 = AtomicU64::new(0);
/// Polls made by a consumer in its step, and polls made by a runner.
pub(crate) static INLINE_POLLS: AtomicU64 = AtomicU64::new(0);
pub(crate) static RUNNER_POLLS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// A turn is being polled on this thread: a wake registered now is the
    /// turn's own, which never waits on the runtime's scheduler.
    static IN_TURN_POLL: Cell<bool> = const { Cell::new(false) };
    /// The loop queue of the consumer that is polling a turn on this
    /// thread (its address; 0: none). Its step runs the queue's jobs before
    /// it takes a request or leaves.
    static SERVED_QUEUE: Cell<usize> = const { Cell::new(0) };
}

/// Whether the wake being registered on this thread is a turn's own
/// ([`handoff`] then makes it without the relay thread).
pub(crate) fn in_turn_poll() -> bool {
    IN_TURN_POLL.with(Cell::get)
}

/// Whether the consumer that polls a turn on this thread right now serves
/// `queue`: a job pushed to it needs no wake-up of the loop.
pub(crate) fn serves(queue: &QueueCore) -> bool {
    SERVED_QUEUE.with(Cell::get) == std::ptr::from_ref(queue) as usize
}

/// Sets a thread-local for a scope and puts the previous value back.
struct Scoped<T: Copy + 'static> {
    cell: &'static std::thread::LocalKey<Cell<T>>,
    previous: T,
}

impl<T: Copy + 'static> Scoped<T> {
    fn set(cell: &'static std::thread::LocalKey<Cell<T>>, value: T) -> Self {
        let previous = cell.with(|c| c.replace(value));
        Self { cell, previous }
    }
}

impl<T: Copy + 'static> Drop for Scoped<T> {
    fn drop(&mut self) {
        self.cell.with(|c| c.set(self.previous));
    }
}

/// What a poll by the consumer came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Inline {
    /// The turn was polled and was woken meanwhile: it can be polled again.
    Woken,
    /// The turn was polled and now waits (or has ended).
    Waits,
    /// The runner is polling it, or this turn is the runner's alone.
    Remote,
}

/// A turn's future and the two sides that poll it.
pub(crate) struct TurnTask {
    future: LevelLock<Option<BoxFuture<'static, ()>>>,
    state: AtomicU8,
    /// The runner owns the turn: a wake goes to it.
    remote: AtomicBool,
    /// The consumer never polls this turn.
    remote_only: bool,
    runner: AtomicWaker,
    runner_started: AtomicBool,
    runtime: tokio::runtime::Handle,
    /// Whether the consumer has polled the turn (counted once).
    polled_inline: AtomicBool,
}

impl TurnTask {
    /// A turn not polled yet. `remote_only` leaves every poll to the
    /// runner; otherwise the consumer, in whose step the turn is made,
    /// polls first.
    pub(crate) fn new(
        future: BoxFuture<'static, ()>,
        runtime: tokio::runtime::Handle,
        remote_only: bool,
    ) -> Arc<Self> {
        if remote_only {
            REMOTE_TURNS.fetch_add(1, Ordering::Relaxed);
        }
        Arc::new(Self {
            future: LevelLock::new(Level::Cell, Some(future)),
            state: AtomicU8::new(NOTIFIED),
            remote: AtomicBool::new(remote_only),
            remote_only,
            runner: AtomicWaker::new(),
            runner_started: AtomicBool::new(false),
            runtime,
            polled_inline: AtomicBool::new(false),
        })
    }

    /// Start a turn the consumer never polls: its first poll is the
    /// runner's.
    pub(crate) fn start(self: &Arc<Self>) {
        if self.remote_only {
            self.kick();
        }
    }

    /// Whether the consumer may poll this turn.
    pub(crate) fn inline(&self) -> bool {
        !self.remote_only
    }

    /// Whether the turn was woken and nobody has polled it since.
    pub(crate) fn notified(&self) -> bool {
        self.state.load(Ordering::SeqCst) & NOTIFIED != 0
    }

    /// Whether somebody is polling the turn right now.
    #[cfg(feature = "rt-testing")]
    pub(crate) fn polled_now(&self) -> bool {
        self.state.load(Ordering::SeqCst) & POLLING != 0
    }

    /// Who owns and polls the turn, for `_bridge_state()`.
    #[cfg(feature = "rt-testing")]
    pub(crate) fn describe(&self) -> String {
        let state = self.state.load(Ordering::SeqCst);
        format!(
            "polling={} notified={} finished={} remote={} remote_only={} runner_started={}",
            state & POLLING != 0,
            state & NOTIFIED != 0,
            state & FINISHED != 0,
            self.remote.load(Ordering::SeqCst),
            self.remote_only,
            self.runner_started.load(Ordering::SeqCst),
        )
    }

    /// The right to poll, taken when nobody polls and the turn has not
    /// ended; the wake mark is cleared with it.
    fn acquire(&self) -> bool {
        let mut seen = self.state.load(Ordering::SeqCst);
        loop {
            if seen & (POLLING | FINISHED) != 0 {
                return false;
            }
            match self.state.compare_exchange_weak(
                seen,
                POLLING,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return true,
                Err(now) => seen = now,
            }
        }
    }

    /// One poll by whoever holds the right to; gives the right back even
    /// when the poll unwinds. `true` when the turn was woken meanwhile.
    fn poll_held(self: &Arc<Self>) -> bool {
        struct Release<'a>(&'a TurnTask);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.state.fetch_and(!POLLING, Ordering::SeqCst);
            }
        }
        let release = Release(self);
        let Some(mut future) = self.future.with(Option::take) else {
            self.state.fetch_or(FINISHED, Ordering::SeqCst);
            return false;
        };
        let waker = waker_ref(self);
        let mut cx = Context::from_waker(&waker);
        let ended = {
            let _own_wakes = Scoped::set(&IN_TURN_POLL, true);
            future.as_mut().poll(&mut cx).is_ready()
        };
        if ended {
            drop(future);
            self.state.fetch_or(FINISHED, Ordering::SeqCst);
            // A runner that waits for a wake sees the end and goes.
            if let Some(waker) = self.runner.take() {
                handoff::relay(waker);
            }
        } else {
            self.future.with(|slot| *slot = Some(future));
        }
        std::mem::forget(release);
        self.state.fetch_and(!POLLING, Ordering::SeqCst) & NOTIFIED != 0
    }

    /// The consumer enters a step: the turn is its own to poll.
    pub(crate) fn attend(&self) {
        if !self.remote_only {
            self.remote.store(false, Ordering::SeqCst);
        }
    }

    /// The consumer leaves its step: the runner owns the turn, and polls it
    /// now if it was woken and not polled.
    pub(crate) fn leave(self: &Arc<Self>) {
        if self.remote_only {
            return;
        }
        self.remote.store(true, Ordering::SeqCst);
        if self.state.load(Ordering::SeqCst) & (NOTIFIED | FINISHED) == NOTIFIED {
            self.kick();
        }
    }

    /// Nobody will step the turn again: the runner takes it to its end.
    pub(crate) fn orphan(self: &Arc<Self>) {
        self.remote.store(true, Ordering::SeqCst);
        if self.state.fetch_or(NOTIFIED, Ordering::SeqCst) & FINISHED == 0 {
            self.kick();
        }
    }

    /// Poll the turn in the consumer's step, on the loop's thread, with
    /// `queue` the loop queue that step serves.
    pub(crate) fn poll_inline(self: &Arc<Self>, queue: &QueueCore) -> Inline {
        if self.remote_only {
            return Inline::Remote;
        }
        if !self.acquire() {
            return if self.state.load(Ordering::SeqCst) & FINISHED != 0 {
                Inline::Waits
            } else {
                Inline::Remote
            };
        }
        if !self.polled_inline.swap(true, Ordering::Relaxed) {
            INLINE_TURNS.fetch_add(1, Ordering::Relaxed);
        }
        INLINE_POLLS.fetch_add(1, Ordering::Relaxed);
        // The turn's timers and spawns need the runtime's context.
        let _runtime = self.runtime.enter();
        let _served = Scoped::set(&SERVED_QUEUE, std::ptr::from_ref(queue) as usize);
        if self.poll_held() {
            Inline::Woken
        } else {
            Inline::Waits
        }
    }

    /// Have the runner look at the turn.
    fn kick(self: &Arc<Self>) {
        if self.runner_started.swap(true, Ordering::SeqCst) {
            if let Some(waker) = self.runner.take() {
                handoff::relay(waker);
            }
            return;
        }
        let runner = self.clone().run();
        if on_runtime_thread() {
            self.runtime.spawn(runner);
        } else {
            let runtime = self.runtime.clone();
            handoff::off_loop(Box::new(move || {
                runtime.spawn(runner);
            }));
        }
    }

    /// The runner: polls the turn whenever it is woken while the runner
    /// owns it, until it ends.
    fn run(self: Arc<Self>) -> impl Future<Output = ()> + Send + 'static {
        poll_fn(move |cx| {
            self.runner.register(cx.waker());
            loop {
                let seen = self.state.load(Ordering::SeqCst);
                if seen & FINISHED != 0 {
                    return Poll::Ready(());
                }
                // Not woken, or the consumer's to poll, or being polled by
                // it: the consumer hands the turn over when it leaves.
                if seen & NOTIFIED == 0
                    || seen & POLLING != 0
                    || !self.remote.load(Ordering::SeqCst)
                    || !self.acquire()
                {
                    return Poll::Pending;
                }
                RUNNER_POLLS.fetch_add(1, Ordering::Relaxed);
                self.poll_held();
            }
        })
    }
}

impl ArcWake for TurnTask {
    fn wake_by_ref(task: &Arc<Self>) {
        task.state.fetch_or(NOTIFIED, Ordering::SeqCst);
        // The consumer in a step sees the mark before it leaves; outside a
        // step the turn is the runner's.
        if task.remote.load(Ordering::SeqCst) {
            task.kick();
        }
    }
}
