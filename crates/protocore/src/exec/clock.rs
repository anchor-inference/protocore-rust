// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Time as the turn sees it.
//!
//! The reference reads time in two ways, and a host can replace either:
//!
//! * [`Clock`] — `time.monotonic()` and `time.time()`, read for durations,
//!   deadlines and timestamps. A test that patches them gets the binding's
//!   clock that reads them back from Python.
//! * [`Timer`] — the event loop's time (`loop.time()`) and its timers
//!   (`loop.call_at`), which `asyncio.sleep`, `wait_for` and `timeout` run
//!   on. A host whose loop keeps virtual time gets the binding's loop timer;
//!   a real loop gets [`TokioTimer`].
//!
//! [`ManualTimer`] is the timer of the crate's own tests: time moves only when
//! the test says so.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use tokio::sync::Notify;

/// `time.monotonic()` and `time.time()`.
pub trait Clock: Send + Sync {
    /// Seconds of a monotonic clock (`time.monotonic()`).
    fn monotonic(&self) -> f64;
    /// Seconds since the Unix epoch (`time.time()`).
    fn time(&self) -> f64;
}

/// The process clocks.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    /// The clock CPython's `time.monotonic()` reads, so that a reading the
    /// host stamps on a run (`_run_started_monotonic`) and one the turn takes
    /// are on one base: `clock_gettime(CLOCK_MONOTONIC)` on Linux and the
    /// other unixes, `CLOCK_UPTIME_RAW` (`mach_absolute_time` in
    /// nanoseconds) on macOS, `QueryPerformanceCounter` on Windows. A clock
    /// of the process's own origin would put a deadline the host computed
    /// from `time.monotonic()` hours or days away from the turn's.
    #[cfg(unix)]
    #[allow(unsafe_code, reason = "the one libc call of the crate")]
    fn monotonic(&self) -> f64 {
        // CPython reads `mach_absolute_time()` on Apple platforms, which is
        // what CLOCK_UPTIME_RAW gives; CLOCK_MONOTONIC there counts the time
        // the machine slept too, so its base moves away from Python's.
        #[cfg(target_vendor = "apple")]
        const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
        #[cfg(not(target_vendor = "apple"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `now` is a valid, writable `timespec`, and `CLOCK` is a
        // clock the platform has; the call writes the reading and nothing
        // else.
        let status = unsafe { libc::clock_gettime(CLOCK, &raw mut now) };
        if status != 0 {
            return monotonic_origin().elapsed().as_secs_f64();
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "time.monotonic() is a float of the same reading"
        )]
        let seconds = now.tv_sec as f64 + now.tv_nsec as f64 / NANOS_PER_SECOND;
        seconds
    }

    /// `QueryPerformanceCounter` over its frequency: CPython 3.13 and later
    /// read it for `time.monotonic()` on Windows. 3.12 reads
    /// `GetTickCount64()`, the milliseconds since boot, which counts from the
    /// same boot to within its tick (about 16 ms), so the two bases agree as
    /// closely as that clock can tell.
    #[cfg(windows)]
    #[allow(unsafe_code, reason = "the one Windows call of the crate")]
    fn monotonic(&self) -> f64 {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryPerformanceCounter(count: *mut i64) -> i32;
            fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
        }
        let mut count = 0_i64;
        let mut frequency = 0_i64;
        // SAFETY: both functions write one `LARGE_INTEGER` (an `i64`) through
        // a valid pointer and touch nothing else; since Windows XP they do
        // not fail, and a zero status is handled anyway.
        let read = unsafe {
            QueryPerformanceFrequency(&raw mut frequency) != 0
                && QueryPerformanceCounter(&raw mut count) != 0
        };
        if !read || frequency <= 0 {
            return monotonic_origin().elapsed().as_secs_f64();
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "time.monotonic() is a float of the same reading"
        )]
        let seconds = (count / frequency) as f64 + (count % frequency) as f64 / frequency as f64;
        seconds
    }

    /// Seconds since this process first read the clock: a platform whose
    /// `time.monotonic()` clock the crate does not know.
    #[cfg(not(any(unix, windows)))]
    fn monotonic(&self) -> f64 {
        monotonic_origin().elapsed().as_secs_f64()
    }

    fn time(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }
}

/// Nanoseconds in a second, for a `timespec`.
#[cfg(unix)]
const NANOS_PER_SECOND: f64 = 1.0e9;

fn monotonic_origin() -> std::time::Instant {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *ORIGIN.get_or_init(std::time::Instant::now)
}

/// The clock and timers of the event loop a turn waits on.
///
/// `now` is measured from an origin of the timer's choosing, like
/// `loop.time()`; only differences and deadlines computed from it mean
/// anything.
pub trait Timer: Send + Sync {
    /// The loop's time (`loop.time()`).
    fn now(&self) -> Duration;
    /// A future that completes once [`now`](Self::now) has reached
    /// `deadline` (`loop.call_at`). Dropping it cancels the timer.
    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'static, ()>;
}

/// A delay in seconds a host or a provider stated, as a [`Duration`], the
/// way `asyncio` takes it: zero for a negative delay or NaN, and
/// [`Duration::MAX`] (never, in effect) for one past what a `Duration`
/// holds or infinity, where `Duration::from_secs_f64` would panic.
pub fn seconds(value: f64) -> Duration {
    if value.is_nan() || value <= 0.0 {
        return Duration::ZERO;
    }
    Duration::try_from_secs_f64(value).unwrap_or(Duration::MAX)
}

/// `asyncio.sleep(delay)` on `timer`.
pub fn sleep(timer: &dyn Timer, delay: Duration) -> impl Future<Output = ()> + Send + 'static {
    timer.sleep_until(timer.now().saturating_add(delay))
}

/// The tokio clock as a [`Timer`]: real time, or tokio's paused time in a
/// test that pauses it.
#[derive(Clone, Copy, Debug)]
pub struct TokioTimer {
    origin: tokio::time::Instant,
}

impl TokioTimer {
    /// The tokio clock.
    pub fn new() -> Self {
        Self {
            origin: tokio::time::Instant::now(),
        }
    }
}

impl Default for TokioTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl Timer for TokioTimer {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'static, ()> {
        // A deadline past what an `Instant` holds is never reached.
        match self.origin.checked_add(deadline) {
            Some(at) => Box::pin(tokio::time::sleep_until(at)),
            None => Box::pin(std::future::pending()),
        }
    }
}

/// A timer whose time moves only by [`advance`](ManualTimer::advance).
///
/// Sleepers wake when an advance takes the time to or past their deadline.
/// Clones share the time.
#[derive(Clone, Debug, Default)]
pub struct ManualTimer {
    inner: Arc<ManualInner>,
}

#[derive(Debug, Default)]
struct ManualInner {
    nanos: AtomicU64,
    moved: Notify,
}

impl ManualTimer {
    /// A timer at time zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// Move the time forward by `by` and wake every sleeper whose deadline
    /// is now reached.
    pub fn advance(&self, by: Duration) {
        let by = u64::try_from(by.as_nanos()).unwrap_or(u64::MAX);
        let _ = self
            .inner
            .nanos
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                Some(n.saturating_add(by))
            });
        self.inner.moved.notify_waiters();
    }
}

impl Timer for ManualTimer {
    fn now(&self) -> Duration {
        Duration::from_nanos(self.inner.nanos.load(Ordering::Acquire))
    }

    fn sleep_until(&self, deadline: Duration) -> BoxFuture<'static, ()> {
        let inner = self.inner.clone();
        Box::pin(async move {
            loop {
                let moved = inner.moved.notified();
                if Duration::from_nanos(inner.nanos.load(Ordering::Acquire)) >= deadline {
                    return;
                }
                moved.await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;

    #[test]
    fn manual_timer_wakes_at_the_deadline_and_not_before() {
        let timer = ManualTimer::new();
        let mut sleeping = sleep(&timer, Duration::from_secs(2)).boxed();
        assert!((&mut sleeping).now_or_never().is_none());
        timer.advance(Duration::from_secs(1));
        assert!((&mut sleeping).now_or_never().is_none());
        timer.advance(Duration::from_secs(1));
        assert!(sleeping.now_or_never().is_some());
        assert_eq!(timer.now(), Duration::from_secs(2));
    }

    #[test]
    fn system_clock_moves_forward() {
        let clock = SystemClock;
        let a = clock.monotonic();
        let b = clock.monotonic();
        assert!(b >= a);
        assert!(clock.time() > 1.0e9);
    }
}
