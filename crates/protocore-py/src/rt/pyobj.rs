// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The calls into the interpreter PyO3 has no safe form of, each behind a
//! safe function whose arguments carry what the call needs. No upstream
//! module.

use pyo3::ffi;
use pyo3::prelude::*;

/// `object.__setattr__(obj, name, value)`, or `object.__delattr__(obj, name)`
/// when `value` is `None`: the interpreter's generic assignment, past a
/// class's own `__setattr__` (which Python refuses to apply through
/// `object.__setattr__` to a class that defines one).
pub(crate) fn generic_setattr(
    obj: &Bound<'_, PyAny>,
    name: &Bound<'_, PyAny>,
    value: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let value = value.map_or(std::ptr::null_mut(), Bound::as_ptr);
    // SAFETY: `obj` and `name` are live objects for the call (the `Bound`s
    // hold a reference each, and prove the thread is attached), `value` is
    // one too or null, which the function takes as a deletion. It neither
    // steals nor keeps a reference, and returns -1 with an exception set on
    // failure (a `name` that is not a `str` included).
    let status = unsafe { ffi::PyObject_GenericSetAttr(obj.as_ptr(), name.as_ptr(), value) };
    match status {
        0 => Ok(()),
        _ => Err(PyErr::fetch(obj.py())),
    }
}

/// How many references `obj` has, the one `obj` holds included. A count
/// read while nothing runs Python code is exact for the GIL build.
pub(crate) fn refcnt(obj: &Bound<'_, PyAny>) -> isize {
    // SAFETY: the `Bound` holds a reference, so the object is live, and
    // proves the thread is attached; the count is read and nothing written.
    unsafe { ffi::Py_REFCNT(obj.as_ptr()) }
}
