// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where the time of a turn through the bridge goes (feature `rt-profile`,
//! never in a release wheel).
//!
//! Each side of a drive keeps a stopwatch ([`Clock`]) and adds the time
//! between two points of its handshake to a named span: how long the turn worked
//! before a request, how long it waited for the answer, how long the
//! consumer's step took before it answered, waited for the next request,
//! made the event a Python object, and how long the host's code ran between
//! two steps. `protocore._rs.native._profile()` reads the spans (count,
//! total and longest, in nanoseconds) and the stretches of work of the turn
//! that took longer than 40 us, each named by the request that
//! ended it; `_profile_reset()` clears both.
//!
//! Without the feature every function here is empty and the calls compile
//! to nothing.

#[cfg(feature = "rt-profile")]
pub(crate) use on::*;

#[cfg(not(feature = "rt-profile"))]
pub(crate) use off::*;

/// The spans of a drive's handshake.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(
    not(feature = "rt-profile"),
    allow(dead_code, reason = "named by calls the feature turns on")
)]
pub(crate) enum Span {
    /// Worker: the turn's own work between an answer and its next request.
    TurnWork,
    /// Worker: an event pushed until the consumer's answer came.
    AckWait,
    /// Worker: an inline call pushed until its result came.
    InlineWait,
    /// The turn polled by its consumer: a sync call of a port made right
    /// there (the host's code).
    SyncCall,
    /// Loop: a step's entry until it answered the previous event.
    StepToAck,
    /// Loop: the answer sent until the next request was taken, the part of
    /// it spent inside the step (spinning).
    RequestWait,
    /// Loop: the step asleep on the turn (a future of the loop).
    Asleep,
    /// Loop: an event made a Python object.
    EventToPy,
    /// Loop: an inline call made and stepped (the host's code).
    InlineCall,
    /// Loop: an event handed out until the step that asks for the next.
    Consumer,
    /// Loop: the loop queue pumped inside a step.
    Pump,
    /// Loop: `start`: the queue, admission, the launch.
    Start,
}

#[cfg(feature = "rt-profile")]
mod on {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    use protocore::exec::lock::{Level, LevelLock};
    use pyo3::prelude::*;
    use pyo3::types::{PyDict, PyList};

    use super::Span;

    /// A stretch of the turn's work longer than this (nanoseconds) is kept
    /// by name.
    const LONG_WORK_NS: u64 = 40_000;
    /// At most this many stretches are kept between two resets.
    const MAX_STRETCHES: usize = 4096;

    const NAMES: &[(Span, &str)] = &[
        (Span::TurnWork, "turn_work"),
        (Span::AckWait, "ack_wait"),
        (Span::InlineWait, "inline_wait"),
        (Span::SyncCall, "sync_call"),
        (Span::StepToAck, "step_to_ack"),
        (Span::RequestWait, "request_wait"),
        (Span::Asleep, "asleep"),
        (Span::EventToPy, "event_to_py"),
        (Span::InlineCall, "inline_call"),
        (Span::Consumer, "consumer"),
        (Span::Pump, "pump"),
        (Span::Start, "start"),
    ];

    struct Slot {
        count: AtomicU64,
        total: AtomicU64,
        longest: AtomicU64,
    }

    impl Slot {
        const fn new() -> Self {
            Self {
                count: AtomicU64::new(0),
                total: AtomicU64::new(0),
                longest: AtomicU64::new(0),
            }
        }
    }

    static SLOTS: [Slot; NAMES.len()] = [const { Slot::new() }; NAMES.len()];
    static STRETCHES: LevelLock<Vec<(String, u64)>> = LevelLock::new(Level::Cell, Vec::new());

    /// Nanoseconds since the first reading, never 0.
    fn now() -> u64 {
        static BASE: OnceLock<Instant> = OnceLock::new();
        let base = match BASE.get() {
            Some(base) => *base,
            None => {
                // Two threads may start the clock at once; one start wins.
                let _ = BASE.set(Instant::now());
                BASE.get().copied().unwrap_or_else(Instant::now)
            }
        };
        u64::try_from(base.elapsed().as_nanos())
            .unwrap_or(u64::MAX)
            .max(1)
    }

    fn record(span: Span, ns: u64) {
        let at = NAMES
            .iter()
            .position(|(s, _)| *s == span)
            .expect("every span is named");
        let s = &SLOTS[at];
        s.count.fetch_add(1, Ordering::Relaxed);
        s.total.fetch_add(ns, Ordering::Relaxed);
        s.longest.fetch_max(ns, Ordering::Relaxed);
    }

    /// The stopwatch of one side of a drive: each lap is the time since the
    /// lap before it.
    pub(crate) struct Clock(AtomicU64);

    impl Clock {
        pub(crate) const fn new() -> Self {
            Self(AtomicU64::new(0))
        }

        /// Start over: the next lap is measured from now.
        pub(crate) fn restart(&self) {
            self.0.store(now(), Ordering::Relaxed);
        }

        fn take(&self) -> Option<u64> {
            let at = now();
            let since = self.0.swap(at, Ordering::Relaxed);
            (since != 0).then(|| at.saturating_sub(since))
        }

        /// The time since the lap before goes to `span`.
        pub(crate) fn lap(&self, span: Span) {
            if let Some(ns) = self.take() {
                record(span, ns);
            }
        }

        /// The time since the lap before was the turn's own work, ended by
        /// the request `label` names.
        pub(crate) fn lap_work(&self, label: impl FnOnce() -> String) {
            let Some(ns) = self.take() else { return };
            record(Span::TurnWork, ns);
            if ns >= LONG_WORK_NS {
                let name = label();
                STRETCHES.with(|s| {
                    if s.len() < MAX_STRETCHES {
                        s.push((name, ns));
                    }
                });
            }
        }
    }

    /// `_profile()`: `{"spans": {name: (count, total_ns, longest_ns)},
    /// "long_work": [(request, ns), ...]}`.
    #[pyfunction]
    pub(crate) fn _profile(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
        let spans = PyDict::new(py);
        for (i, (_, name)) in NAMES.iter().enumerate() {
            let s = &SLOTS[i];
            spans.set_item(
                name,
                (
                    s.count.load(Ordering::Relaxed),
                    s.total.load(Ordering::Relaxed),
                    s.longest.load(Ordering::Relaxed),
                ),
            )?;
        }
        let stretches = STRETCHES.with(|s| s.clone());
        let out = PyDict::new(py);
        out.set_item("spans", spans)?;
        out.set_item("long_work", PyList::new(py, stretches)?)?;
        Ok(out)
    }

    /// `_profile_reset()`: forget everything measured so far.
    #[pyfunction]
    pub(crate) fn _profile_reset() {
        for s in &SLOTS {
            s.count.store(0, Ordering::Relaxed);
            s.total.store(0, Ordering::Relaxed);
            s.longest.store(0, Ordering::Relaxed);
        }
        STRETCHES.with(Vec::clear);
    }

    pub(crate) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
        ns.add_function(wrap_pyfunction!(_profile, ns)?)?;
        ns.add_function(wrap_pyfunction!(_profile_reset, ns)?)
    }
}

#[cfg(not(feature = "rt-profile"))]
mod off {
    use pyo3::prelude::*;

    use super::Span;

    /// Nothing is measured without the feature.
    pub(crate) struct Clock;

    impl Clock {
        pub(crate) const fn new() -> Self {
            Self
        }

        #[inline(always)]
        pub(crate) fn restart(&self) {}

        #[inline(always)]
        pub(crate) fn lap(&self, _span: Span) {}

        #[inline(always)]
        pub(crate) fn lap_work(&self, _label: impl FnOnce() -> String) {}
    }

    pub(crate) fn register(_ns: &Bound<'_, PyModule>) -> PyResult<()> {
        Ok(())
    }
}
