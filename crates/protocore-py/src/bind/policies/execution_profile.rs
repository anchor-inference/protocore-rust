// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.execution_profile`: the plan profile as a
//! tool-visibility mask.
//!
//! The mask, the allowlist and the write class are the crate's; this side
//! reads the policy, the role map and the constants the host passes and
//! builds the `ToolVisibilityPolicy` it gets back.

use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::runtime::execution_profile as profile_rules;
use pyo3::prelude::*;
use pyo3::types::PyFrozenSet;

use crate::bind::leaves::add_function;
use crate::compat::convert::{model_from_host, model_to_host};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const MODULE: &str = "protocore.runtime.execution_profile";
const POLICY: &str = "protocore.contracts.tool_registry.ToolVisibilityPolicy";

/// The names in a comma-separated list, each stripped, empty ones dropped.
#[pyfunction]
fn parse_csv_names<'py>(py: Python<'py>, raw: &str) -> PyResult<Bound<'py, PyFrozenSet>> {
    PyFrozenSet::new(py, profile_rules::parse_csv_names(raw))
}

fn roles_of(roles: &Bound<'_, PyAny>) -> PyResult<ToolRoleMap> {
    Ok(roles.cast::<PyToolRoleMap>()?.get().inner.clone())
}

/// The host's tools that change state - the ones a plan-only run loses.
#[pyfunction]
fn write_class<'py>(
    py: Python<'py>,
    roles: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    PyFrozenSet::new(py, profile_rules::write_class(&roles_of(roles)?))
}

/// Intersect an existing policy with the published plan allowlist.
#[pyfunction]
#[pyo3(signature = (policy, *, profile, rc, roles=None))]
fn apply_execution_profile(
    py: Python<'_>,
    policy: &Bound<'_, PyAny>,
    profile: &str,
    rc: &Bound<'_, PyAny>,
    roles: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let constants = snapshot_of(rc)?;
    if !constants.execution_profile_plan_enabled || profile != "plan" {
        // The policy comes back as it is (the reference returns the object).
        return Ok(policy.clone().unbind());
    }
    let read: ToolVisibilityPolicy = model_from_host(policy, POLICY)?;
    let roles = match roles {
        Some(given) => roles_of(given)?,
        None => ToolRoleMap::default(),
    };
    let masked = profile_rules::apply_execution_profile(&read, profile, &*constants, &roles);
    model_to_host(py, POLICY, &masked)
}

/// Whether the plan profile withholds `name`.
#[pyfunction]
#[pyo3(signature = (name, *, profile, rc))]
fn plan_forbids(name: &str, profile: &str, rc: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(profile_rules::plan_forbids(
        name,
        profile,
        &*snapshot_of(rc)?,
    ))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(parse_csv_names, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(write_class, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(apply_execution_profile, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(plan_forbids, &ns)?)?;
    Ok(())
}
