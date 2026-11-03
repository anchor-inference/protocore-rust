// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_arguments`: one named value out of raw tool
//! arguments.
//!
//! With the native `ToolRoleMap` and a slot member the spellings come from
//! the crate; any other `roles` is asked `roles.aliases(slot)` as the
//! reference asks it. The canonical path pair applies when `slot` is the
//! facade's `ToolArgumentSlot.path` itself (an identity test, as in the
//! reference). The arguments are read as Python objects: the reference reads
//! a `dict` with `.get` and keeps the first `str` it finds.

use protocore::contracts::tool_roles::ToolArgumentSlot;
use protocore::runtime::tool_arguments::{PATH_ARG_KEYS, argument_names as core_names};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple};

use super::{add_function, facade_attr};
use crate::types::tool_roles::PyToolRoleMap;

const MODULE: &str = "protocore.runtime.tool_arguments";

fn names<'py>(slot: &Bound<'py, PyAny>, roles: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = slot.py();
    let path = facade_attr(py, "protocore.contracts.tool_roles", "ToolArgumentSlot")?
        .getattr(ToolArgumentSlot::Path.as_str())?;
    let is_path = slot.is(&path);
    let native_slot = slot
        .cast::<PyString>()
        .ok()
        .and_then(|text| text.to_str().ok().and_then(ToolArgumentSlot::from_value));
    if let (Ok(map), Some(native)) = (roles.cast::<PyToolRoleMap>(), native_slot) {
        let inner = &map.get().inner;
        let declared = inner.aliases(native);
        if !declared.is_empty() || is_path {
            // With nothing declared, the crate falls back to the path pair.
            return Ok(PyTuple::new(py, core_names(native, inner))?.into_any());
        }
        return Ok(PyTuple::empty(py).into_any());
    }
    let declared = roles.call_method1("aliases", (slot,))?;
    if declared.is_truthy()? {
        return Ok(declared);
    }
    if is_path {
        return Ok(PyTuple::new(py, PATH_ARG_KEYS)?.into_any());
    }
    Ok(PyTuple::empty(py).into_any())
}

/// Every spelling to try for `slot`, in priority order.
#[pyfunction]
#[pyo3(signature = (slot, *, roles))]
fn argument_names<'py>(
    slot: &Bound<'py, PyAny>,
    roles: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    names(slot, roles)
}

fn first_string<'py>(
    arguments: &Bound<'py, PyAny>,
    slot: &Bound<'py, PyAny>,
    roles: &Bound<'py, PyAny>,
    accept_empty: bool,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Ok(mapping) = arguments.cast::<PyDict>() else {
        return Ok(None);
    };
    let exact = mapping.is_exact_instance_of::<PyDict>();
    for name in names(slot, roles)?.try_iter()? {
        let name = name?;
        let value = if exact {
            mapping.get_item(&name)?
        } else {
            Some(mapping.call_method1("get", (&name,))?)
        };
        if let Some(value) = value
            && value.is_instance_of::<PyString>()
            && (accept_empty || value.is_truthy()?)
        {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

/// The first non-empty string `arguments` carries for `slot`, or `None`.
#[pyfunction]
#[pyo3(signature = (arguments, slot, *, roles))]
fn string_argument<'py>(
    arguments: &Bound<'py, PyAny>,
    slot: &Bound<'py, PyAny>,
    roles: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    first_string(arguments, slot, roles, false)
}

/// As `string_argument`, but an empty string counts as present.
#[pyfunction]
#[pyo3(signature = (arguments, slot, *, roles))]
fn present_string_argument<'py>(
    arguments: &Bound<'py, PyAny>,
    slot: &Bound<'py, PyAny>,
    roles: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    first_string(arguments, slot, roles, true)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add("_PATH_ARG_KEYS", PyTuple::new(py, PATH_ARG_KEYS)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(argument_names, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(string_argument, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(present_string_argument, &ns)?)?;
    Ok(())
}
