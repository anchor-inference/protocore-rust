// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Helpers the providers' bindings share: the dataclass declarations a
//! native class carries so `dataclasses.fields`, `replace` and `is_dataclass` read
//! it as the pin's dataclass.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple, PyType};

/// One field of a dataclass: its name, its annotation as the pin writes it
/// (the module uses `from __future__ import annotations`), and its default.
pub(crate) struct Field<'py> {
    pub name: &'static str,
    pub annotation: &'static str,
    pub default: Option<Bound<'py, PyAny>>,
}

/// Give `class` the declarations `@dataclass(frozen=..., slots=...)` gives
/// the pin's class: `__dataclass_fields__`, `__dataclass_params__`,
/// `__match_args__`, `__annotations__`. They are taken from a dataclass
/// `dataclasses.make_dataclass` builds with the same fields, so they are what
/// the running interpreter's `dataclasses` writes.
pub(crate) fn declare_dataclass(
    class: &Bound<'_, PyType>,
    fields: Vec<Field<'_>>,
    frozen: bool,
) -> PyResult<()> {
    let py = class.py();
    let dataclasses = py.import("dataclasses")?;
    let mut specs = Vec::new();
    let annotations = PyDict::new(py);
    for field in fields {
        annotations.set_item(field.name, field.annotation)?;
        let spec = match field.default {
            Some(default) => {
                let kwargs = PyDict::new(py);
                kwargs.set_item("default", default)?;
                let made = dataclasses.call_method("field", (), Some(&kwargs))?;
                PyTuple::new(
                    py,
                    [
                        field.name.into_pyobject(py)?.into_any(),
                        field.annotation.into_pyobject(py)?.into_any(),
                        made,
                    ],
                )?
            }
            None => PyTuple::new(
                py,
                [
                    field.name.into_pyobject(py)?.into_any(),
                    field.annotation.into_pyobject(py)?.into_any(),
                ],
            )?,
        };
        specs.push(spec);
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("frozen", frozen)?;
    let model = dataclasses.call_method(
        "make_dataclass",
        (class.name()?, PyList::new(py, specs)?),
        Some(&kwargs),
    )?;
    for name in [
        "__dataclass_fields__",
        "__dataclass_params__",
        "__match_args__",
    ] {
        class.setattr(name, model.getattr(name)?)?;
    }
    class.setattr("__annotations__", annotations)?;
    Ok(())
}

/// `dataclasses.FrozenInstanceError(f"cannot assign to field {name!r}")`.
pub(crate) fn frozen_error(py: Python<'_>, name: &str) -> PyErr {
    match py
        .import("dataclasses")
        .and_then(|m| m.getattr("FrozenInstanceError"))
        .and_then(|class| class.call1((format!("cannot assign to field '{name}'"),)))
    {
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
}
