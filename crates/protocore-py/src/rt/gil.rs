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
//! calling thread holds any native lock. `clippy.toml` denies
//! `Python::attach` and its variants everywhere else.

use pyo3::prelude::*;

/// Run `f` with the GIL held. Panics when the thread holds a native lock.
// The one place the binding attaches to the interpreter directly: under a
// native lock hold neither a port call nor the GIL.
#[allow(clippy::disallowed_methods)]
pub(crate) fn py_enter<F, R>(f: F) -> R
where
    F: for<'py> FnOnce(Python<'py>) -> R,
{
    let held = protocore::exec::lock::locks_held();
    assert!(
        held == 0,
        "the GIL is taken while this thread holds {held} native lock(s)"
    );
    Python::attach(f)
}
