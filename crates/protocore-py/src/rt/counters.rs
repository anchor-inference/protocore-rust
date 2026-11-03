// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Process counters of the native turn, read through
//! `protocore._rs.runtime_info()`.
//!
//! Each counter only grows. The gate reads them before and after every test
//! node and checks that a node that drove a turn on the reference drove one
//! natively on the wheel (`drives_native` moved), and that no turn ran
//! otherwise (`drives_total` moved more than `drives_native`). The other
//! counters say what a turn cost the host: inline calls of host objects
//! made on the consumer's task, tasks branched for host calls, synchronous
//! calls of host objects made without a hop, and GIL entries on the
//! runtime's worker threads.
//!
//! The two drive counters are bumped in different places, so one can move
//! without the other:
//!
//! - `drives_total` counts every turn that was driven at all: each drive of a
//!   turn the bridge starts ([`super::drive::launch`] of a body whose
//!   `is_turn` holds; a native coroutine that is a step of the runtime, not
//!   a turn, does not count), and each
//!   turn a Python path of the facade runs, which reports itself through
//!   `protocore._rs.note_python_drive()`;
//! - `drives_native` counts the turns the native engine executed: the
//!   engine's turn body calls [`note_native_turn`] when its turn starts. A
//!   bridge drive of anything else (the bridge's own test turn) counts only
//!   in `drives_total`, and so does a Python turn.

use std::sync::atomic::{AtomicU64, Ordering};

use pyo3::prelude::*;
use pyo3::types::PyDict;

/// A process-wide counter that only grows.
pub(crate) struct Counter(AtomicU64);

impl Counter {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Count one more.
    pub(crate) fn bump(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Drives the native turn executed.
pub(crate) static DRIVES_NATIVE: Counter = Counter::new();
/// Drives of any kind; more than `DRIVES_NATIVE` means a turn ran elsewhere.
pub(crate) static DRIVES_TOTAL: Counter = Counter::new();
/// Calls of host objects run inline on the consumer's task.
pub(crate) static INLINE_HOST_CALLS: Counter = Counter::new();
/// Tasks branched on the host's loop for host calls.
pub(crate) static BRANCH_HOST_TASKS: Counter = Counter::new();
/// Synchronous calls of host objects made directly, without a hop.
pub(crate) static SYNC_DIRECT_CALLS: Counter = Counter::new();
/// GIL entries on the runtime's worker threads (feature `count-gil`).
#[cfg(feature = "count-gil")]
pub(crate) static PY_ENTER_ON_WORKERS: Counter = Counter::new();

/// A turn of the native engine started: its turn body calls this as the
/// turn begins (not the bridge's `launch`, which counts every drive).
#[allow(dead_code)]
pub(crate) fn note_native_turn() {
    DRIVES_NATIVE.bump();
}

/// `note_python_drive()`: a Python path of the facade ran a turn (not the
/// native engine); it counts in `drives_total` only.
#[pyfunction]
fn note_python_drive() {
    DRIVES_TOTAL.bump();
}

/// The counters by name, in a fixed order; GIL entries only where they are
/// counted (feature `count-gil`).
const COUNTERS: &[(&str, &Counter)] = &[
    ("drives_native", &DRIVES_NATIVE),
    ("drives_total", &DRIVES_TOTAL),
    ("inline_host_calls", &INLINE_HOST_CALLS),
    ("branch_host_tasks", &BRANCH_HOST_TASKS),
    ("sync_direct_calls", &SYNC_DIRECT_CALLS),
    #[cfg(feature = "count-gil")]
    ("py_enter_on_workers", &PY_ENTER_ON_WORKERS),
];

/// `runtime_info() -> dict[str, int]`: every counter of this process.
#[pyfunction]
fn runtime_info(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    for &(name, counter) in COUNTERS {
        out.set_item(name, counter.get())?;
    }
    Ok(out)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(runtime_info, m)?)?;
    m.add_function(wrap_pyfunction!(note_python_drive, m)?)
}
