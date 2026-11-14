// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One level of a recursive walk over Python objects. No upstream module.
//!
//! A walk over what a caller handed over (a dict of metadata, a template
//! variable, a value being written out as JSON) nests as deep as the object
//! does, and a Python object can hold itself. The reference's walks over the
//! same objects are either Python functions or the interpreter's own C code
//! (`json.dumps`, `repr`, `==`), and both end in `RecursionError` when the
//! interpreter's limit is reached. A level of a native walk is entered
//! through [`Level::enter`], which counts it in the same place the
//! interpreter counts its C recursion (`Py_EnterRecursiveCall`), so the
//! walk stops where `json.dumps` would and a cycle ends in that error too,
//! and which also refuses when the thread's own stack is nearly gone
//! ([`protocore::exec::stack::room`]): a debug build, a host thread started
//! with a small `threading.stack_size()` and a tokio worker all have less
//! stack than the interpreter's limit assumes. Such a walk never switches
//! stacks (see `protocore::exec::stack`).

use std::ffi::CStr;

use pyo3::exceptions::PyRecursionError;
use pyo3::ffi;
use pyo3::prelude::*;

/// A level of a walk; leaving it is dropping it.
pub(crate) struct Level(std::marker::PhantomData<*const ()>);

impl Level {
    /// Enter one level of a walk, or the `RecursionError` the reference
    /// raises there; `where_` completes its message, as the interpreter's
    /// own (`" while encoding a JSON object"`).
    pub(crate) fn enter(py: Python<'_>, where_: &'static CStr) -> PyResult<Self> {
        room(where_)?;
        // SAFETY: `py` proves this thread is attached to the interpreter,
        // which is all the call needs; it only counts the level and sets a
        // `RecursionError` when the count passes the limit (nonzero return).
        if unsafe { ffi::Py_EnterRecursiveCall(where_.as_ptr()) } != 0 {
            return Err(PyErr::fetch(py));
        }
        Ok(Self(std::marker::PhantomData))
    }
}

/// The stack half of [`Level::enter`], for a walk over native data that may
/// still call the host: the `RecursionError` when the thread's stack is
/// nearly gone.
pub(crate) fn room(where_: &'static CStr) -> PyResult<()> {
    if protocore::exec::stack::room() {
        return Ok(());
    }
    Err(PyRecursionError::new_err(format!(
        "{}{}",
        protocore::exec::stack::TOO_DEEP,
        where_.to_string_lossy()
    )))
}

impl Drop for Level {
    fn drop(&mut self) {
        // SAFETY: a `Level` exists only after a successful
        // `Py_EnterRecursiveCall` on this thread, and it is neither `Send`
        // nor dropped after the walk lets go of the interpreter: every walk
        // holds its `Python` token for as long as its levels live.
        unsafe { ffi::Py_LeaveRecursiveCall() };
    }
}
