// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyFrozenSet, PyModule};

use protocore::runtime::execution_profile::{
    WRITE_CLASS, apply_execution_profile, parse_csv_names, plan_forbids,
};

use crate::compat::register_submodule;
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::tool_registry::{policy_from_py, wrap_policy};

/// Split a comma-separated list into the names it carries.
#[pyfunction]
#[pyo3(name = "parse_csv_names")]
fn parse_csv_names_py(py: Python<'_>, raw: &str) -> PyResult<Py<PyAny>> {
    Ok(PyFrozenSet::new(py, parse_csv_names(raw))?
        .into_any()
        .unbind())
}

/// Intersect an existing policy with the published plan allowlist.
#[pyfunction]
#[pyo3(name = "apply_execution_profile", signature = (policy, *, profile, rc))]
fn apply_execution_profile_py(
    py: Python<'_>,
    policy: Bound<'_, PyAny>,
    profile: &str,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let parsed = policy_from_py(&policy)?;
    let snapshot = snapshot_from_py(&rc)?;
    wrap_policy(py, apply_execution_profile(&parsed, profile, &snapshot))
}

/// Whether a plan profile refuses this tool outright.
#[pyfunction]
#[pyo3(name = "plan_forbids", signature = (name, *, profile, rc))]
fn plan_forbids_py(name: &str, profile: &str, rc: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(plan_forbids(name, profile, &snapshot_from_py(&rc)?))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "execution_profile",
        "protocore._native.runtime.execution_profile",
    )?;
    m.add("WRITE_CLASS", PyFrozenSet::new(m.py(), WRITE_CLASS)?)?;
    m.add_function(wrap_pyfunction!(parse_csv_names_py, &m)?)?;
    m.add_function(wrap_pyfunction!(apply_execution_profile_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_forbids_py, &m)?)?;
    Ok(())
}
