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

use pyo3::prelude::*;

#[cfg(feature = "count-gil")]
use super::counters::PY_ENTER_ON_WORKERS;
use super::host_error::HostError;
#[cfg(feature = "count-gil")]
use super::runtime::on_runtime_thread;

/// How many times a thread of the runtime has taken the GIL.
#[cfg(feature = "count-gil")]
pub(crate) fn worker_entries() -> u64 {
    PY_ENTER_ON_WORKERS.get()
}

#[cfg(feature = "count-gil")]
fn count() {
    if on_runtime_thread() {
        PY_ENTER_ON_WORKERS.bump();
    }
}

#[cfg(not(feature = "count-gil"))]
fn count() {}

/// The one place the binding attaches to the interpreter directly: under a
/// native lock hold neither a port call nor the GIL, which both callers below
/// have checked.
#[allow(clippy::disallowed_methods)]
fn attach<F, R>(f: F) -> R
where
    F: for<'py> FnOnce(Python<'py>) -> R,
{
    count();
    Python::attach(f)
}

/// Run `f` with the GIL held. Panics when the thread holds a native lock.
pub(crate) fn py_enter<F, R>(f: F) -> R
where
    F: for<'py> FnOnce(Python<'py>) -> R,
{
    let held = protocore::exec::lock::locks_held();
    assert!(
        held == 0,
        "the GIL is taken while this thread holds {held} native lock(s)"
    );
    attach(f)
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
    Ok(attach(f))
}
