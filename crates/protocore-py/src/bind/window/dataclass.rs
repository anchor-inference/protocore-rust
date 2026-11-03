// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The dataclass shape of the window's native classes.
//!
//! `ResultProjection`, `ManifestDiff` and `CompactCheckpoint` are dataclasses
//! of the pin with methods, so the facade cannot copy them and the extension
//! builds them. What makes `dataclasses.fields`, `replace`, `asdict` and
//! `is_dataclass` see one is three class attributes: `__dataclass_fields__`
//! (real `dataclasses.Field` objects), `__dataclass_params__` and
//! `__match_args__`. They are taken from a dataclass the standard library
//! builds with the same fields, defaults and parameters, so they are exactly
//! what the interpreter in use would have made, on every version.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple, PyType};

/// A field's default.
pub(super) enum FieldDefault {
    /// Required.
    None,
    /// `= value`.
    Value(Py<PyAny>),
    /// `field(default_factory=list)`.
    List,
}

/// Give `class` the dataclass attributes of a dataclass with `fields`
/// (name, annotation as the pin writes it, default).
pub(super) fn shape(
    py: Python<'_>,
    class: &Bound<'_, PyType>,
    fields: &[(&str, &str, FieldDefault)],
    frozen: bool,
) -> PyResult<()> {
    let dataclasses = py.import("dataclasses")?;
    let field = dataclasses.getattr("field")?;
    let spec = PyList::empty(py);
    for (name, annotation, default) in fields {
        let item = match default {
            FieldDefault::None => PyTuple::new(
                py,
                [
                    name.into_pyobject(py)?.into_any(),
                    annotation.into_pyobject(py)?.into_any(),
                ],
            )?,
            FieldDefault::Value(value) => {
                let kwargs = PyDict::new(py);
                kwargs.set_item("default", value.bind(py))?;
                PyTuple::new(
                    py,
                    [
                        name.into_pyobject(py)?.into_any(),
                        annotation.into_pyobject(py)?.into_any(),
                        field.call((), Some(&kwargs))?,
                    ],
                )?
            }
            FieldDefault::List => {
                let kwargs = PyDict::new(py);
                kwargs.set_item("default_factory", py.get_type::<PyList>())?;
                PyTuple::new(
                    py,
                    [
                        name.into_pyobject(py)?.into_any(),
                        annotation.into_pyobject(py)?.into_any(),
                        field.call((), Some(&kwargs))?,
                    ],
                )?
            }
        };
        spec.append(item)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("frozen", frozen)?;
    let name = class.name()?;
    let model = dataclasses
        .getattr("make_dataclass")?
        .call((name, spec), Some(&kwargs))?;
    for attr in [
        "__dataclass_fields__",
        "__dataclass_params__",
        "__match_args__",
    ] {
        class.setattr(attr, model.getattr(attr)?)?;
    }
    Ok(())
}
