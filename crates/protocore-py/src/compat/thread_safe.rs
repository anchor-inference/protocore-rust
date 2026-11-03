// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.native.thread_safe(obj)`: the host says the sync methods of
//! `obj` may run on a thread of the runtime, outside its event loop.
//!
//! The mark is an attribute of the object (or of its class, when a class is
//! marked: every instance then is). An object that takes no attribute - a
//! `__slots__` class, a builtin - is remembered by identity, and kept alive,
//! in a table of the extension.
//!
//! Read when the object becomes a port (handed to the engine or assigned to
//! one); marking it later changes nothing for a port already made.

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyDict;

use super::host::THREAD_SAFE_ATTR;

static UNATTRIBUTED: PyOnceLock<Py<PyDict>> = PyOnceLock::new();

fn table(py: Python<'_>) -> &Bound<'_, PyDict> {
    UNATTRIBUTED
        .get_or_init(py, || PyDict::new(py).unbind())
        .bind(py)
}

/// Whether `obj` is in the table of objects that took no attribute.
pub(crate) fn marked(obj: &Bound<'_, PyAny>) -> bool {
    let py = obj.py();
    let key = obj.as_ptr() as usize;
    matches!(table(py).get_item(key), Ok(Some(found)) if found.is(obj))
}

/// Mark `obj` thread-safe and return it (usable as a class decorator).
#[pyfunction]
pub(crate) fn thread_safe(obj: Bound<'_, PyAny>) -> PyResult<Bound<'_, PyAny>> {
    if obj.setattr(THREAD_SAFE_ATTR, true).is_err() {
        table(obj.py()).set_item(obj.as_ptr() as usize, &obj)?;
    }
    Ok(obj)
}
