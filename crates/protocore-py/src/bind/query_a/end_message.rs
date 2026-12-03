// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_end_message_with_results(engine, flags, policies, end)` (`query.py:5042`):
//! the async generator of `end_message.py` over the names of the module, the
//! shape the reference's is. The turn itself runs the crate's
//! `end_message_with_results`.

use std::ffi::CString;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

/// The Python half of `_end_message_with_results` (`end_message.py`).
const SOURCE: &str = include_str!("end_message.py");

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = ns.py();
    let source = CString::new(SOURCE).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let module = PyModule::from_code(
        py,
        &source,
        c"<protocore._rs: query.end_message>",
        c"protocore._rs_query_end_message",
    )?;
    module.delattr("__file__")?;
    let function = module.getattr("build")?.call1((ns,))?;
    ns.add("_end_message_with_results", function)?;
    Ok(())
}
