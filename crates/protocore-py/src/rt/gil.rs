// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The one way the binding takes the GIL from native code.
//!
//! Under a native state lock a thread calls no port and does not take the
//! GIL: a thread holding the GIL may be waiting for that lock, and the two
//! would wait for each other. [`py_enter`] asks
//! `protocore::exec::lock::locks_held()` first and refuses - a panic, since
//! it is a broken rule and not a condition to recover from - when the
//! calling thread holds any native lock; [`py_try_enter`] is the same check
//! returning [`HostError::LockOrder`] instead, for the bridge's own paths,
//! and panics too in a debug build. `clippy.toml` denies `Python::attach` and
//! its variants everywhere else.
//!
//! With the feature `count-gil`, every entry made from a thread of the tokio
//! runtime is counted (`worker_entries`, `py_enter_on_workers`): the bridge runs all Python on the thread of the
//! host's loop, so a native turn takes the GIL on a worker only to wake a loop
//! without a file descriptor to wake it by, to look whether a loop it waits
//! for has closed, or to deliver a log record from outside any turn.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pyo3::prelude::*;

use super::runtime::on_runtime_thread;

#[cfg(feature = "count-gil")]
use super::counters::PY_ENTER_ON_WORKERS;
use super::host_error::HostError;

/// How many times a thread of the runtime has taken the GIL.
#[cfg(feature = "count-gil")]
pub(crate) fn worker_entries() -> u64 {
    PY_ENTER_ON_WORKERS.get()
}

#[cfg(feature = "count-gil")]
thread_local! {
    /// The entries this thread made (`_py_enters`, a build with
    /// `rt-testing`): a call that holds the GIL already makes none.
    static ENTRIES_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many times this thread entered the interpreter through the bridge.
#[cfg(all(feature = "count-gil", feature = "rt-testing"))]
pub(crate) fn entries_here() -> u64 {
    ENTRIES_HERE.with(std::cell::Cell::get)
}

#[cfg(feature = "count-gil")]
fn count() {
    ENTRIES_HERE.with(|n| n.set(n.get() + 1));
    if on_runtime_thread() {
        PY_ENTER_ON_WORKERS.bump();
    }
}

#[cfg(not(feature = "count-gil"))]
fn count() {}

/// The interpreter is shutting down: no thread of the runtime takes the GIL
/// any more (set by `_shutdown`, the binding's `atexit` hook).
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
/// Threads of the runtime between the look at [`SHUTTING_DOWN`] and the end
/// of their time with the GIL.
static ENTERING: AtomicUsize = AtomicUsize::new(0);
/// How long `_shutdown` waits for the threads of the runtime that are
/// already on their way to the GIL.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(1);

/// The one place the binding attaches to the interpreter directly: under a
/// native lock hold neither a port call nor the GIL, which both callers below
/// have checked.
///
/// A thread of the runtime is a thread Python does not know. One that asks
/// for the GIL once the interpreter finalizes is ended by CPython inside
/// `take_gil` (`pthread_exit`): its Rust frames unwind with the thread
/// counted as holding the GIL, so what they drop is freed without it, or
/// the forced unwind aborts the process. So such a thread does not attach
/// once `_shutdown` has run (and `_shutdown` waits for the ones already on
/// their way), nor when the interpreter is finalizing (`try_attach`):
/// `None` then. A thread of the host attaches as always.
#[allow(clippy::disallowed_methods)]
fn attach<F, R>(f: F) -> Option<R>
where
    F: for<'py> FnOnce(Python<'py>) -> R,
{
    count();
    if !on_runtime_thread() {
        return Some(Python::attach(f));
    }
    ENTERING.fetch_add(1, Ordering::SeqCst);
    let out = if SHUTTING_DOWN.load(Ordering::SeqCst) {
        None
    } else {
        Python::try_attach(f)
    };
    ENTERING.fetch_sub(1, Ordering::SeqCst);
    out
}

/// The token of a GIL this thread already holds, for code that runs inside
/// a call the interpreter made on this thread but has no token handed to it:
/// a default expression of a signature, a traversal of the collector, a view
/// that asserts it is used on the thread of the call that made it. It takes
/// nothing: no entry is counted and no native lock is checked, since the
/// thread is attached already.
///
/// # Safety
///
/// The calling thread must hold the GIL for as long as the token is used.
#[allow(clippy::disallowed_methods)]
pub(crate) unsafe fn held<'py>() -> Python<'py> {
    // SAFETY: the caller guarantees the GIL is held by this thread.
    unsafe { Python::assume_attached() }
}

/// `_shutdown()`: the binding's `atexit` hook. From now on no thread of the
/// runtime takes the GIL; the ones already waiting for it get it while this
/// waits (at most [`SHUTDOWN_WAIT`]) with the GIL released.
#[pyfunction]
#[pyo3(name = "_shutdown")]
pub(crate) fn shutdown(py: Python<'_>) {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    crate::log_bridge::drain_off_loop(py);
    py.detach(|| {
        let start = Instant::now();
        while ENTERING.load(Ordering::SeqCst) > 0 && start.elapsed() < SHUTDOWN_WAIT {
            std::thread::yield_now();
        }
    });
}

/// Run `f` with the GIL held. Panics when the thread holds a native lock.
///
/// A thread of the runtime that may not take the GIL any more (the
/// interpreter is shutting down) never returns: it parks until the process
/// ends, as CPython parks a thread of its own that asks for the GIL then.
pub(crate) fn py_enter<F, R>(f: F) -> R
where
    F: for<'py> FnOnce(Python<'py>) -> R,
{
    let held = protocore::exec::lock::locks_held();
    assert!(
        held == 0,
        "the GIL is taken while this thread holds {held} native lock(s)"
    );
    match attach(f) {
        Some(out) => out,
        None => loop {
            std::thread::park();
        },
    }
}

/// [`py_enter`] that answers [`HostError::LockOrder`] instead of taking the
/// GIL under a native lock (a debug build panics, with the backtrace).
pub(crate) fn py_try_enter<F, R>(f: F) -> Result<R, HostError>
where
    F: for<'py> FnOnce(Python<'py>) -> R,
{
    let held = protocore::exec::lock::locks_held();
    if held > 0 {
        debug_assert!(
            held == 0,
            "the GIL is asked for while this thread holds {held} native lock(s)"
        );
        return Err(HostError::LockOrder { held });
    }
    attach(f).ok_or(HostError::LoopClosed)
}
