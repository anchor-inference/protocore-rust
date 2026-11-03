// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.tool_chunking`: which tools the chunk-recovery
//! protocol can repair, over the facade's `ToolRoleMap` and role sets.

use pyo3::prelude::*;
use pyo3::types::PySet;
use pyo3::wrap_pyfunction;

use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.contracts.tool_chunking";
const CONTENT_FIELD: &str = "content";

/// The host's tools whose cut `content` body the chunk protocol can repair.
#[pyfunction]
fn chunkable_content_mutation_names<'py>(roles: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = roles.py();
    let byte_producing = facade_attr(py, "protocore.contracts.tool_roles", "BYTE_PRODUCING_ROLES")?;
    let args = pyo3::types::PyTuple::new(
        py,
        byte_producing.try_iter()?.collect::<PyResult<Vec<_>>>()?,
    )?;
    roles.call_method1("names_with", args)
}

/// Whether a tool is a chunkable content-mutation tool.
#[pyfunction]
#[pyo3(signature = (*, tool_name, required, chunkable_flag, roles=None))]
fn is_chunkable_content_mutation<'py>(
    tool_name: &Bound<'py, PyAny>,
    required: &Bound<'py, PyAny>,
    chunkable_flag: &Bound<'py, PyAny>,
    roles: Option<Bound<'py, PyAny>>,
) -> PyResult<bool> {
    let py = tool_name.py();
    let roles = match roles {
        Some(given) => given,
        None => facade_attr(py, "protocore.contracts.tool_roles", "EMPTY_TOOL_ROLE_MAP")?,
    };
    let required_set = if required.is_truthy()? {
        PySet::new(py, required.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
    } else {
        PySet::empty(py)?
    };
    if !required_set.contains(CONTENT_FIELD)? {
        return Ok(false);
    }
    if chunkable_flag.is(&true.into_pyobject(py)?.to_owned()) {
        return Ok(true);
    }
    Ok(tool_name.is_truthy()? && chunkable_content_mutation_names(&roles)?.contains(tool_name)?)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(chunkable_content_mutation_names, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(is_chunkable_content_mutation, &ns)?,
    )?;
    Ok(())
}
