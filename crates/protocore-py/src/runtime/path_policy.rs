// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule};

use protocore::runtime::path_policy as policy;

use crate::compat::register_submodule;
use crate::contracts::runtime_constants::snapshot_from_py;

/// Return a deny reason or `None`. Flags off → always `None`.
#[pyfunction]
#[pyo3(name = "deny_reason", signature = (path, *, workspace_root, user_id, rc))]
fn deny_reason_py(
    path: &str,
    workspace_root: &str,
    user_id: &str,
    rc: Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let snapshot = snapshot_from_py(&rc)?;
    Ok(policy::deny_reason(
        path,
        workspace_root,
        user_id,
        &snapshot,
    ))
}

/// Filesystem-looking tokens in a Bash command. URLs are skipped.
#[pyfunction]
#[pyo3(name = "paths_in_command")]
fn paths_in_command_py(py: Python<'_>, command: Option<&str>) -> PyResult<Py<PyList>> {
    Ok(PyList::new(py, policy::paths_in_command(command.unwrap_or("")))?.unbind())
}

/// True when the path names somebody else's workspace.
#[pyfunction]
#[pyo3(name = "foreign_user_path")]
fn foreign_user_path_py(path: &str, user_id: &str) -> bool {
    policy::foreign_user_path(path, user_id)
}

/// The deny globs a snapshot configures, in the order it wrote them.
#[pyfunction]
#[pyo3(name = "_globs")]
fn globs_py(rc: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let configured: String = rc.getattr("path_protection_deny_globs")?.extract()?;
    Ok(protocore::runtime::path_policy::deny_globs(&configured))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "path_policy",
        "protocore._native.runtime.path_policy",
    )?;
    m.add_function(wrap_pyfunction!(deny_reason_py, &m)?)?;
    m.add_function(wrap_pyfunction!(paths_in_command_py, &m)?)?;
    m.add_function(wrap_pyfunction!(foreign_user_path_py, &m)?)?;
    m.add_function(wrap_pyfunction!(globs_py, &m)?)?;
    Ok(())
}
