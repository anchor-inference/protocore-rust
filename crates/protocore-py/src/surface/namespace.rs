// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One namespace of the extension per module of the package.
//!
//! The pin binds the same short name in several modules (`ToolDispatcher`,
//! `is_enabled`, `_utcnow`, ...), so the extension does not publish what it
//! builds in one flat namespace: what the facade module `protocore.a.b`
//! imports lives in `protocore._rs.a.b`, a module object registered in
//! `sys.modules` under that name, so `from protocore._rs.a.b import X` works.
//! Names of the package's root module live in `protocore._rs` itself.
//!
//! An area publishes a name with [`publish`] (or takes the namespace with
//! [`module`] and adds to it), from its own `register()`.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

const PACKAGE: &str = "protocore";
const EXTENSION: &str = "protocore._rs";

/// The namespace of the package module `qualname` (`"protocore.a.b"`),
/// created with its parents on first use.
pub(crate) fn module<'py>(
    rs: &Bound<'py, PyModule>,
    qualname: &str,
) -> PyResult<Bound<'py, PyModule>> {
    let py = rs.py();
    if qualname == PACKAGE {
        return Ok(rs.clone());
    }
    let Some(path) = qualname.strip_prefix("protocore.") else {
        return Err(pyo3::exceptions::PyValueError::new_err(format!(
            "{qualname} is not a module of the package"
        )));
    };
    let modules = py
        .import("sys")?
        .getattr("modules")?
        .cast_into::<PyDict>()?;
    let mut parent = rs.clone();
    let mut dotted = EXTENSION.to_string();
    for part in path.split('.') {
        dotted.push('.');
        dotted.push_str(part);
        let child = match modules.get_item(&dotted)? {
            Some(found) => found.cast_into::<PyModule>()?,
            None => {
                let made = PyModule::new(py, &dotted)?;
                made.setattr("__package__", &dotted)?;
                modules.set_item(&dotted, &made)?;
                made
            }
        };
        if !parent.hasattr(part)? {
            parent.setattr(part, &child)?;
        }
        parent = child;
    }
    Ok(parent)
}

/// Publish `value` as `name` of the package module `qualname`.
pub(crate) fn publish<'py>(
    rs: &Bound<'py, PyModule>,
    qualname: &str,
    name: &str,
    value: impl IntoPyObject<'py>,
) -> PyResult<()> {
    let target = module(rs, qualname)?;
    target.add(name, value)
}
