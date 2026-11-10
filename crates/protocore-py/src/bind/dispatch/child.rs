// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.child_capabilities`: what a child run may do.
//!
//! The narrowing is the crate's (`protocore::runtime::child_capabilities`).
//! The definition is read by the three fields the reference reads; a role
//! map of the host's own type is asked `names_with` for the two roles the
//! narrowing withholds, as the reference asks it.

use std::collections::BTreeSet;

use protocore::contracts::tool_roles::{ToolRole, ToolRoleMap};
use protocore::runtime::child_capabilities::{self as core, ParentCapabilities, UNBOUNDED_DEPTH};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyFrozenSet, PyInt, PyString};

use crate::bind::leaves::{add_function, facade_attr};
use crate::native_dataclass;
use crate::types::tool_roles::PyToolRoleMap;

const MODULE: &str = "protocore.runtime.child_capabilities";
const ROLES_MODULE: &str = "protocore.contracts.tool_roles";

native_dataclass!(
    PyParentCapabilities,
    "ParentCapabilities",
    "protocore.runtime.child_capabilities"
);

native_dataclass!(
    PyChildCapabilities,
    "ChildCapabilities",
    "protocore.runtime.child_capabilities"
);

fn strings(items: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    items.try_iter()?.map(|item| item?.extract()).collect()
}

/// The stricter of two permission modes, or the parent's when unrankable.
#[pyfunction]
#[pyo3(signature = (parent, child, *, order=None))]
fn stricter_permission_mode(
    parent: &str,
    child: &str,
    order: Option<&Bound<'_, PyAny>>,
) -> PyResult<String> {
    let order = match order {
        Some(order) => strings(order)?,
        None => Vec::new(),
    };
    Ok(core::stricter_permission_mode(parent, child, &order))
}

/// The crate's map for the two roles the narrowing reads.
fn narrowing_roles(roles: &Bound<'_, PyAny>) -> PyResult<ToolRoleMap> {
    if let Ok(native) = roles.cast::<PyToolRoleMap>() {
        return Ok(native.get().inner.clone());
    }
    let py = roles.py();
    let role = facade_attr(py, ROLES_MODULE, "ToolRole")?;
    let mut map = ToolRoleMap::default();
    for (member, native) in [
        ("never_delegated", ToolRole::NeverDelegated),
        ("delegates_work", ToolRole::DelegatesWork),
    ] {
        let names = roles.call_method1("names_with", (role.getattr(member)?,))?;
        for name in strings(&names)? {
            map = map.with_tool(&name, [native]);
        }
    }
    Ok(map)
}

/// The capabilities a child run gets under ``definition``.
#[pyfunction]
#[pyo3(signature = (parent, definition, *, roles=None, max_depth=UNBOUNDED_DEPTH, permission_mode_order=None))]
fn narrow_child_capabilities(
    py: Python<'_>,
    parent: &Bound<'_, PyAny>,
    definition: &Bound<'_, PyAny>,
    roles: Option<&Bound<'_, PyAny>>,
    max_depth: i64,
    permission_mode_order: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyChildCapabilities>> {
    let roles = match roles {
        Some(roles) => roles.clone(),
        None => facade_attr(py, ROLES_MODULE, "EMPTY_TOOL_ROLE_MAP")?,
    };
    let ceiling = ParentCapabilities {
        tools: strings(&parent.getattr("tools")?)?.into_iter().collect(),
        permission_mode: parent.getattr("permission_mode")?.extract()?,
        depth: parent.getattr("depth")?.extract()?,
    };
    let order = match permission_mode_order {
        Some(order) => strings(order)?,
        None => Vec::new(),
    };
    let child = core::narrow_declared(
        &ceiling,
        &strings(&definition.getattr("tool_whitelist")?)?,
        &strings(&definition.getattr("blocked_tools")?)?,
        &definition.getattr("permission_mode")?.extract::<String>()?,
        &narrowing_roles(&roles)?,
        max_depth,
        &order,
    );
    let tools: BTreeSet<String> = child.tools;
    Py::new(
        py,
        PyChildCapabilities::of(vec![
            PyFrozenSet::new(py, tools)?.into_any().unbind(),
            PyString::new(py, &child.permission_mode)
                .into_any()
                .unbind(),
            PyInt::new(py, child.depth).into_any().unbind(),
            PyBool::new(py, child.may_spawn)
                .to_owned()
                .into_any()
                .unbind(),
        ]),
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyParentCapabilities>()?;
    ns.add_class::<PyChildCapabilities>()?;
    ns.add("_UNBOUNDED_DEPTH", UNBOUNDED_DEPTH)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(stricter_permission_mode, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(narrow_child_capabilities, &ns)?,
    )?;
    Ok(())
}
