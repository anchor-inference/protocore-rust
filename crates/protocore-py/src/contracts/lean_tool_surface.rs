// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule, PySet};

use protocore::contracts::lean_tool_surface as lean;
use protocore::contracts::lean_tool_surface::{
    LEAN_TOOL_ANSWER, LEAN_TOOL_EXEC, LEAN_TOOL_FIND, LEAN_TOOL_NAMES, LEAN_TOOL_READ,
    LEAN_TOOL_READ_SILENT, LEAN_TOOL_SEARCH, LEAN_TOOL_WRITE, TOOL_SURFACE_PROFILE_LEAN,
    TOOL_SURFACE_PROFILE_LEGACY, TOOL_SURFACE_PROFILES, grounding_tracked_tools, is_lean_tool,
    lean_tool_definition, lean_tool_surface, select_tool_surface_profile,
};

use crate::contracts::types::wrap_tool_definition;

#[pyfunction]
fn py_is_lean_tool(name: &str) -> bool {
    is_lean_tool(name)
}

#[pyfunction]
fn py_lean_tool_definition(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    let def = lean_tool_definition(name).map_err(|n| pyo3::exceptions::PyKeyError::new_err(n))?;
    Ok(wrap_tool_definition(py, def)?.into_any())
}

#[pyfunction]
fn py_lean_tool_surface(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let defs: Vec<Py<PyAny>> = lean_tool_surface()
        .into_iter()
        .map(|d| wrap_tool_definition(py, d).map(|p| p.into_any()))
        .collect::<PyResult<_>>()?;
    Ok(PyList::new(py, defs)?.unbind().into_any())
}

#[pyfunction]
#[pyo3(signature = (profile, *, valid=None))]
fn py_select_tool_surface_profile(profile: &str, valid: Option<Vec<String>>) -> String {
    match valid {
        Some(v) => {
            let refs: Vec<&str> = v.iter().map(String::as_str).collect();
            select_tool_surface_profile(profile, &refs)
        }
        None => select_tool_surface_profile(profile, &TOOL_SURFACE_PROFILES),
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = crate::compat::register_submodule(
        parent,
        "lean_tool_surface",
        "protocore._native.contracts.lean_tool_surface",
    )?;
    // Each lean tool's schema as the document it is, and each description,
    // read from the same tables the surface itself is built from. The facade
    // reads the documents back as the model class: the class lives in a module
    // that cannot be imported while this one is still being built.
    let documents = pyo3::types::PyDict::new(py);
    for (name, schema) in lean::schemas() {
        documents.set_item(
            name,
            crate::compat::json_to_py(py, &crate::compat::dump_value(&schema)?)?,
        )?;
    }
    m.add("SCHEMA_DOCUMENTS", documents)?;
    let described = pyo3::types::PyDict::new(py);
    for name in LEAN_TOOL_NAMES {
        if let Some(text) = lean::descriptions().get(name) {
            described.set_item(name, *text)?;
        }
    }
    m.add("_DESCRIPTIONS", described)?;
    m.add("TOOL_SURFACE_PROFILE_LEGACY", TOOL_SURFACE_PROFILE_LEGACY)?;
    m.add("TOOL_SURFACE_PROFILE_LEAN", TOOL_SURFACE_PROFILE_LEAN)?;
    m.add("LEAN_TOOL_EXEC", LEAN_TOOL_EXEC)?;
    m.add("LEAN_TOOL_READ", LEAN_TOOL_READ)?;
    m.add("LEAN_TOOL_READ_SILENT", LEAN_TOOL_READ_SILENT)?;
    m.add("LEAN_TOOL_WRITE", LEAN_TOOL_WRITE)?;
    m.add("LEAN_TOOL_FIND", LEAN_TOOL_FIND)?;
    m.add("LEAN_TOOL_SEARCH", LEAN_TOOL_SEARCH)?;
    m.add("LEAN_TOOL_ANSWER", LEAN_TOOL_ANSWER)?;
    m.add(
        "LEAN_TOOL_NAMES",
        pyo3::types::PyTuple::new(py, LEAN_TOOL_NAMES.iter().copied())?,
    )?;
    m.add(
        "TOOL_SURFACE_PROFILES",
        pyo3::types::PyTuple::new(py, TOOL_SURFACE_PROFILES.iter().copied())?,
    )?;
    let tracked = PySet::new(py, grounding_tracked_tools().into_iter())?;
    m.add("GROUNDING_TRACKED_TOOLS", tracked)?;
    m.add_function(wrap_pyfunction!(py_is_lean_tool, &m)?)?;
    m.add_function(wrap_pyfunction!(py_lean_tool_definition, &m)?)?;
    m.add_function(wrap_pyfunction!(py_lean_tool_surface, &m)?)?;
    m.add_function(wrap_pyfunction!(py_select_tool_surface_profile, &m)?)?;
    m.setattr("is_lean_tool", m.getattr("py_is_lean_tool")?)?;
    m.setattr(
        "lean_tool_definition",
        m.getattr("py_lean_tool_definition")?,
    )?;
    m.setattr("lean_tool_surface", m.getattr("py_lean_tool_surface")?)?;
    m.setattr(
        "select_tool_surface_profile",
        m.getattr("py_select_tool_surface_profile")?,
    )?;
    Ok(())
}
