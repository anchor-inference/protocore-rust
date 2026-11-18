// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The pin's signatures on the callables the extension cannot state itself.
//!
//! An extension type reads as `(*args, **kwargs)` to `inspect.signature`,
//! and a native coroutine function is not one to
//! `inspect.iscoroutinefunction` (so `mock.create_autospec` makes a
//! `MagicMock` of `QueryEngine.resume_from_snapshot`). The tables
//! `export/scripts/gen_pin_signatures.py` writes from the pin's own
//! `inspect.signature` are applied here, once, when the extension loads
//! (`facade_signatures/apply.py`): a class gets a `__signature__` built on
//! its first use, an `async` function or method a Python function over the
//! native one with the pin's signature and nature. The rows are parsed on
//! the first `inspect.signature` of anything they describe: importing the
//! package builds no signature.

use std::ffi::CString;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

const APPLY: &str = include_str!("facade_signatures/apply.py");
const INDEX: &str = include_str!("facade_signatures/index.json");
const ROWS: &str = include_str!("facade_signatures/rows.json");

/// Apply the tables to every namespace of the extension. Run last, when
/// every class and function is registered. The keys the tables name that
/// the extension does not hold (or could not change) are published as
/// `protocore._rs._pin_signatures_missing`, for the binding's tests.
pub(crate) fn apply(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let source = CString::new(APPLY).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let module = PyModule::from_code(
        py,
        &source,
        c"<protocore._rs: signatures>",
        c"protocore._rs_signatures",
    )?;
    module.delattr("__file__")?;
    let loads = py.import("json")?.getattr("loads")?;
    let tables = loads.call1((INDEX,))?;
    let rows = module.getattr("lazy_rows")?.call1((ROWS,))?;
    let (_, missing): (usize, Vec<String>) = module
        .getattr("apply")?
        .call1((
            tables.get_item("callables")?,
            tables.get_item("class_keys")?,
            rows,
        ))?
        .extract()?;
    m.add("_pin_signatures_missing", missing)?;
    Ok(())
}
