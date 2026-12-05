// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A short spin across the drive's handshake, instead of a sleep and a wake.
//!
//! A turn and its consumer hand every event over in lockstep: the turn
//! pushes the event and waits for the consumer to ask for the next one; the
//! consumer takes it, runs its `async for` body, asks for the next one and
//! waits for the turn to push it. Each of the two waits used to end in a
//! sleep - the worker parked until the relay thread woke its task, the loop
//! in `epoll` until the turn's `write(2)` - so one event cost two wake-ups
//! of a sleeping thread (about 25 us on a loaded machine), while the other
//! side usually answers within a few microseconds.
//!
//! So each side first spins, for at most the budget, on the very thing it
//! waits for: the worker on the consumer's answer ([`super::handoff`]), the
//! loop's thread on the drive's next request. Nothing about the handshake
//! changes - the same lockstep, no event made before the consumer asked for
//! it, the same cancellation and close paths - only the way a side waits.
//!
//! A spin that runs out of budget turns spinning off for the next
//! [`WAITS_WITHOUT_SPIN_AFTER_A_MISS`] waits of that side of that drive: a
//! consumer that takes long over its events (a host that awaits I/O between
//! them), or a turn that waits on a provider, costs one budget of spinning
//! per that many events, not one per event, and a drive whose other side
//! speeds up again spins again soon.
//!
//! The budget is a property of the process, like the number of workers:
//! `PROTOCORE_RT_SPIN_US` (microseconds; `0` turns spinning off), read at
//! the first spin.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The environment variable that sets the budget, in microseconds.
pub(crate) const SPIN_ENV: &str = "PROTOCORE_RT_SPIN_US";
/// The budget when the variable is not set: well above one handshake of a
/// consumer that only takes its event, well below a millisecond of the
/// loop's thread.
pub(crate) const DEFAULT_SPIN: Duration = Duration::from_micros(50);
/// How long one step of a consumer's task may go on through handshakes a
/// spin ended before it sleeps on the turn again, letting the loop run its
/// other callbacks: a turn whose events all come at once must not hold the
/// loop for the whole turn.
pub(crate) const MAX_STEP_THROUGH_SPINS: Duration = Duration::from_micros(500);
/// Waits that sleep without a spin after a spin ran out of budget.
pub(crate) const WAITS_WITHOUT_SPIN_AFTER_A_MISS: u32 = 8;
/// Spins between two reads of the clock.
const SPINS_PER_CLOCK_READ: u32 = 64;

/// The budget of one spin; zero when spinning is off.
pub(crate) fn budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    if let Some(budget) = BUDGET.get() {
        return *budget;
    }
    // Two threads may read the variable at once; both read the same value.
    let read = match std::env::var(SPIN_ENV) {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u64>()
            .map_or(DEFAULT_SPIN, Duration::from_micros),
        _ => DEFAULT_SPIN,
    };
    let _ = BUDGET.set(read);
    read
}

/// What the spins of the process did, for `runtime_info()`.
pub(crate) struct SpinStats {
    /// Waits a spin ended.
    pub(crate) hits: AtomicU64,
    /// Spins that ran out of budget.
    pub(crate) misses: AtomicU64,
}

pub(crate) static STATS: SpinStats = SpinStats {
    hits: AtomicU64::new(0),
    misses: AtomicU64::new(0),
};

/// Between two reads of the clock: the other side may be waiting for this
/// very CPU (more threads than cores), so a spin lets it run. With a core
/// to spare the yield returns at once.
#[cfg(not(target_vendor = "apple"))]
fn let_the_other_side_run() {
    std::thread::yield_now();
}

/// On macOS a yield is not a yield but a sleep: `sched_yield` is
/// `swtch_pri(0)`, which, whenever another thread wants the CPU, depresses
/// the caller to the lowest priority for a whole scheduling quantum (10 ms).
/// On a loaded machine every spin that yielded then cost the spinning side
/// ten milliseconds - the loop's thread among them, which spins with the
/// GIL held - instead of its 50 us budget: a turn of a few handshakes took
/// tens of milliseconds, and the bridge's lock-order test ran past its 30 s
/// deadline in most full-suite runs on the 3-CPU macOS arm64 runner, while
/// it never did on Linux (arm64 included), Windows or macOS x86_64. So the
/// spin only spins there: at worst it burns its budget and the side sleeps
/// on its wake-up, as it would after any miss.
#[cfg(target_vendor = "apple")]
fn let_the_other_side_run() {
    std::hint::spin_loop();
}

/// One side of one drive's handshake: whether it spins before it sleeps.
pub(crate) struct Spinner {
    /// Waits left that sleep without a spin.
    skip: AtomicU32,
}

impl Spinner {
    pub(crate) const fn new() -> Self {
        Self {
            skip: AtomicU32::new(0),
        }
    }

    /// Spin until `ready` answers, for at most the budget. `None` when the
    /// budget ran out (the next waits of this side then sleep at once), when
    /// this wait is one of those, or when spinning is off.
    pub(crate) fn spin<T>(&self, mut ready: impl FnMut() -> Option<T>) -> Option<T> {
        let budget = budget();
        if budget.is_zero() {
            return None;
        }
        let skip = self.skip.load(Ordering::Relaxed);
        if skip > 0 {
            self.skip.store(skip - 1, Ordering::Relaxed);
            return None;
        }
        let start = Instant::now();
        let mut spins: u32 = 0;
        loop {
            if let Some(found) = ready() {
                STATS.hits.fetch_add(1, Ordering::Relaxed);
                return Some(found);
            }
            spins = spins.wrapping_add(1);
            if spins.is_multiple_of(SPINS_PER_CLOCK_READ) {
                if start.elapsed() >= budget {
                    self.skip
                        .store(WAITS_WITHOUT_SPIN_AFTER_A_MISS, Ordering::Relaxed);
                    STATS.misses.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                let_the_other_side_run();
            } else {
                std::hint::spin_loop();
            }
        }
    }
}
