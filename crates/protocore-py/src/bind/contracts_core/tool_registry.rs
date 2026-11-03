// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.tool_registry`: the visibility policy and the tool
//! groups as models of the base, over the crate's.

use protocore::contracts::tool_registry::{TOOL_GROUP_LOADS, ToolGroup, ToolVisibilityPolicy};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;
use pyo3::wrap_pyfunction;
use pyo3::exceptions::PyValueError;
use pyo3::types::{PyDict, PyString, PyTuple};

use crate::bind::leaves::{add_function, facade_attr};
use crate::bind::contracts_core::support::getattr_opt;

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.tool_registry";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyToolVisibilityPolicy,
    "ToolVisibilityPolicy",
    "protocore.contracts.tool_registry",
    ToolVisibilityPolicy,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolVisibilityPolicy, "ToolVisibilityPolicy");
crate::model_pydantic_schema!(PyToolVisibilityPolicy);

frozen_py_model!(
    PyToolGroup,
    "ToolGroup",
    "protocore.contracts.tool_registry",
    ToolGroup,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolGroup, "ToolGroup");
crate::model_pydantic_schema!(PyToolGroup);

const INSTRUCTIONS_MAX_CHARS: usize = 8000;

/// Whether `name` is dispatchable under `policy` (`None` = no restriction).
#[pyfunction]
fn policy_admits(policy: &Bound<'_, PyAny>, name: &Bound<'_, PyAny>) -> PyResult<bool> {
    if policy.is_none() {
        return Ok(true);
    }
    let blocked = policy.getattr("blocked")?;
    if blocked.is_truthy()? && blocked.contains(name)? {
        return Ok(false);
    }
    let visible = policy.getattr("visible")?;
    if visible.is_truthy()? {
        return Ok(visible.contains(name)?
            || policy.getattr("pinned")?.contains(name)?
            || policy.getattr("forced_pinned")?.contains(name)?);
    }
    Ok(true)
}

/// The `ToolGroup` a `declare_group` call describes, checked.
#[pyfunction]
#[pyo3(signature = (name, description, *, dynamic=None, prefix=None, load=None, instructions=None))]
fn make_tool_group<'py>(
    name: &Bound<'py, PyAny>,
    description: &Bound<'py, PyAny>,
    dynamic: Option<Bound<'py, PyAny>>,
    prefix: Option<Bound<'py, PyAny>>,
    load: Option<Bound<'py, PyAny>>,
    instructions: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = name.py();
    if !name.is_truthy()? {
        return Err(PyValueError::new_err("a tool group needs a name"));
    }
    let load = load.unwrap_or_else(|| PyString::new(py, "auto").into_any());
    let loads = PyTuple::new(py, TOOL_GROUP_LOADS)?;
    if !loads.contains(&load)? {
        return Err(PyValueError::new_err(format!(
            "tool group {}: load must be one of {}, got {}",
            name.repr()?,
            loads.repr()?,
            load.repr()?
        )));
    }
    let instructions = instructions.unwrap_or_else(|| PyString::new(py, "").into_any());
    let rules = instructions.call_method0("strip")?;
    let length = rules.len()?;
    if length > INSTRUCTIONS_MAX_CHARS {
        return Err(PyValueError::new_err(format!(
            "tool group {}: instructions run to {length} characters, over the {INSTRUCTIONS_MAX_CHARS} allowed",
            name.repr()?
        )));
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("name", name)?;
    kwargs.set_item("description", description)?;
    kwargs.set_item(
        "dynamic",
        dynamic.unwrap_or_else(|| false.into_pyobject(py).expect("bool").to_owned().into_any()),
    )?;
    let prefix = match prefix {
        Some(prefix) if prefix.is_truthy()? => prefix,
        _ => PyString::new(py, "").into_any(),
    };
    kwargs.set_item("prefix", prefix)?;
    kwargs.set_item("load", load)?;
    kwargs.set_item("instructions", rules)?;
    facade_attr(py, MODULE, "ToolGroup")?.call((), Some(&kwargs))
}

/// The block a group's rules are given in, wherever they are given.
#[pyfunction]
#[pyo3(signature = (group, instructions, mark=None))]
fn group_rules_text<'py>(
    group: &Bound<'py, PyAny>,
    instructions: &Bound<'py, PyAny>,
    mark: Option<Bound<'py, PyAny>>,
) -> PyResult<String> {
    let group = group.str()?;
    let heading = match mark {
        Some(mark) if mark.is_truthy()? => format!("Rules for the {group} tools [{}]:", mark.str()?),
        _ => format!("Rules for the {group} tools:"),
    };
    Ok(format!("{heading}\n{}", instructions.call_method0("strip")?.str()?))
}

/// The name of the group `tool` belongs to, or `""` for none.
#[pyfunction]
fn tool_group_of<'py>(
    tool: &Bound<'py, PyAny>,
    groups: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = tool.py();
    let empty = PyString::new(py, "").into_any();
    if let Some(explicit) = getattr_opt(tool, "tool_group")? {
        if explicit.is_instance_of::<PyString>() && explicit.is_truthy()? {
            return Ok(explicit);
        }
    }
    let mut best = empty;
    let mut best_length = 0usize;
    let name = tool.getattr("name")?;
    for group in groups.try_iter()? {
        let group = group?;
        let prefix = group.getattr("prefix")?;
        if prefix.is_truthy()?
            && name.call_method1("startswith", (&prefix,))?.is_truthy()?
            && prefix.len()? > best_length
        {
            best = group.getattr("name")?;
            best_length = prefix.len()?;
        }
    }
    Ok(best)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyToolVisibilityPolicy>()?;
    ns.add_class::<PyToolGroup>()?;
    ns.add("TOOL_GROUP_LOADS", PyTuple::new(m.py(), TOOL_GROUP_LOADS)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(policy_admits, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(make_tool_group, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(group_rules_text, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(tool_group_of, &ns)?)?;
    Ok(())
}
