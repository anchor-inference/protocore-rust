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
//! interpreter's limit is reached. A level of a native walk runs through
//! [`level`], which counts it in the same place the interpreter counts its C
//! recursion (`Py_EnterRecursiveCall`), so the walk stops where `json.dumps`
//! would and a cycle ends in that error too, and which runs the level with
//! [`protocore::exec::stack::ROOM`] of stack in hand, on a heap segment
//! when the thread has less (`protocore::exec::stack::grow`): a debug build,
//! a host thread started with a small `threading.stack_size()` and a tokio
//! worker walk as deep as the main thread does, and stop by depth only.
//!
//! CPython 3.14 counts C recursion by the stack pointer, which it does not
//! look at on a segment; there the levels are counted here as well, against
//! the interpreter's recursion limit (`sys.getrecursionlimit()`).

use std::cell::Cell;
use std::ffi::CStr;
use std::sync::OnceLock;

use pyo3::exceptions::PyRecursionError;
use pyo3::ffi;
use pyo3::prelude::*;

thread_local! {
    /// The levels of walks open on this thread.
    static LEVELS: Cell<usize> = const { Cell::new(0) };
}

/// Whether the interpreter counts C recursion by the stack pointer
/// (CPython 3.14 and later), and so not on a segment.
fn counts_by_stack(py: Python<'_>) -> bool {
    static BY_STACK: OnceLock<bool> = OnceLock::new();
    if let Some(known) = BY_STACK.get() {
        return *known;
    }
    // Two threads may read the version at once; both read the same.
    let known = py.version_info() >= (3, 14);
    let _ = BY_STACK.set(known);
    known
}

/// A level of a walk; leaving it is dropping it.
pub(crate) struct Level(std::marker::PhantomData<*const ()>);

impl Level {
    /// Enter one level of a walk, or the `RecursionError` the reference
    /// raises there; `where_` completes its message, as the interpreter's
    /// own (`" while encoding a JSON object"`).
    pub(crate) fn enter(py: Python<'_>, where_: &'static CStr) -> PyResult<Self> {
        room(where_)?;
        Self::count(py, where_)
    }

    /// [`Level::enter`] without the stack's check: the level of a walk
    /// [`level`] runs where the stack has room.
    fn count(py: Python<'_>, where_: &'static CStr) -> PyResult<Self> {
        let open = LEVELS.with(Cell::get);
        if counts_by_stack(py) {
            // SAFETY: `py` proves this thread is attached to the
            // interpreter; the call only reads the limit.
            let limit = usize::try_from(unsafe { ffi::Py_GetRecursionLimit() }).unwrap_or(0);
            if open >= limit {
                return Err(PyRecursionError::new_err(format!(
                    "{}{}",
                    protocore::exec::stack::TOO_DEEP,
                    where_.to_string_lossy()
                )));
            }
        }
        // SAFETY: `py` proves this thread is attached to the interpreter,
        // which is all the call needs; it only counts the level and sets a
        // `RecursionError` when the count passes the limit (nonzero return).
        if unsafe { ffi::Py_EnterRecursiveCall(where_.as_ptr()) } != 0 {
            return Err(PyErr::fetch(py));
        }
        LEVELS.with(|levels| levels.set(open + 1));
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
        LEVELS.with(|levels| levels.set(levels.get().saturating_sub(1)));
        // SAFETY: a `Level` exists only after a successful
        // `Py_EnterRecursiveCall` on this thread, and it is neither `Send`
        // nor dropped after the walk lets go of the interpreter: every walk
        // holds its `Python` token for as long as its levels live.
        unsafe { ffi::Py_LeaveRecursiveCall() };
    }
}

/// Run `body`, one level of a walk that may enter the host: counted as
/// [`Level`] counts it (the reference's `RecursionError` past the
/// interpreter's limit, `where_` completing its message), and run with
/// [`protocore::exec::stack::ROOM`] of stack, on a heap segment when the
/// thread has less.
pub(crate) fn level<R>(
    py: Python<'_>,
    where_: &'static CStr,
    body: impl FnOnce() -> PyResult<R>,
) -> PyResult<R> {
    level_with(py, where_, body)
}

/// [`level`] of a walk whose error is its own.
pub(crate) fn level_with<R, E: From<PyErr>>(
    py: Python<'_>,
    where_: &'static CStr,
    body: impl FnOnce() -> Result<R, E>,
) -> Result<R, E> {
    let _level = Level::count(py, where_)?;
    protocore::exec::stack::grow(body)
}
