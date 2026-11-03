// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Helpers the modules of this area share: Python's `getattr(obj, name,
//! None)` and chaining a lazy name builder onto a module
//! another area already gave one.

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyTuple};

/// `getattr(obj, name, None)`: only an `AttributeError` is an absent
/// attribute; any other exception goes up.
pub(crate) fn getattr_opt<'py>(
    obj: &Bound<'py, PyAny>,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    match obj.getattr(name) {
        Ok(found) => Ok(Some(found)),
        Err(err) if err.is_instance_of::<PyAttributeError>(obj.py()) => Ok(None),
        Err(err) => Err(err),
    }
}

/// A builder of the names of one module this area publishes lazily.
pub(crate) type Build = fn(Python<'_>, &str) -> PyResult<Option<Py<PyAny>>>;

/// Make the namespace of `qualname` answer the names `build` knows, on first
/// access, and hand every other name to the `__getattr__` the namespace had
/// (another area's lazy names), or raise `AttributeError` when it had none.
pub(crate) fn chain_lazy(
    m: &Bound<'_, PyModule>,
    qualname: &'static str,
    build: Build,
) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, qualname)?;
    let previous: Option<Py<PyAny>> = ns.getattr("__getattr__").ok().map(Bound::unbind);
    let target: Py<PyModule> = ns.clone().unbind();
    let getattr = PyCFunction::new_closure(
        m.py(),
        Some(c"__getattr__"),
        None,
        move |args: &Bound<'_, PyTuple>,
              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let py = args.py();
            let name: String = args.get_item(0)?.extract()?;
            if let Some(value) = build(py, &name)? {
                target.bind(py).setattr(name.as_str(), value.bind(py))?;
                return Ok(value);
            }
            if let Some(previous) = &previous {
                return previous.bind(py).call1((name,)).map(Bound::unbind);
            }
            Err(PyAttributeError::new_err(format!(
                "module 'protocore._rs{}' has no attribute '{name}'",
                &qualname["protocore".len()..]
            )))
        },
    )?;
    ns.setattr("__getattr__", getattr)?;
    Ok(())
}
