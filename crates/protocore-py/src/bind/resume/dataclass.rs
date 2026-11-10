// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The dataclass shape of the area's native classes (`RuleFile`,
//! `QueuedPrompt`, `QueueSync`, `QueueMerge`): `__dataclass_fields__`,
//! `__dataclass_params__` and `__match_args__` taken from a dataclass the
//! standard library builds with the same fields and parameters, so
//! `dataclasses.fields`, `replace`, `asdict` and `is_dataclass` see what
//! the interpreter in use would have made.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple, PyType};

/// A field's default.
pub(super) enum FieldDefault {
    /// Required.
    Required,
    /// `field(default_factory=list)`.
    List,
}

/// Give `class` the dataclass attributes of a dataclass with `fields`.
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
        let name = name.into_pyobject(py)?.into_any();
        let annotation = annotation.into_pyobject(py)?.into_any();
        let item = match default {
            FieldDefault::Required => PyTuple::new(py, [name, annotation])?,
            FieldDefault::List => {
                let kwargs = PyDict::new(py);
                kwargs.set_item("default_factory", py.get_type::<PyList>())?;
                PyTuple::new(py, [name, annotation, field.call((), Some(&kwargs))?])?
            }
        };
        spec.append(item)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("frozen", frozen)?;
    kwargs.set_item("slots", true)?;
    let model = dataclasses
        .getattr("make_dataclass")?
        .call((class.name()?, spec), Some(&kwargs))?;
    for attr in [
        "__dataclass_fields__",
        "__dataclass_params__",
        "__match_args__",
    ] {
        class.setattr(attr, model.getattr(attr)?)?;
    }
    Ok(())
}
