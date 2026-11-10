// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_deferral` over `protocore::runtime::tool_deferral`.
//!
//! Bound: the constants, the rules mark, `ToolDeferral` (a native frozen
//! dataclass) and `NO_DEFERRAL`, `discovery_tool_names`,
//! `group_load_overflow`, `plan_tool_deferral`, `render_tool_catalogue` and
//! `held_call_text`, and `tool_group_states` / `_group_of`, which read the
//! engine's registry and context manager as the reference does. A tool is read as the reference reads it: `name`,
//! `definition`, `getattr(tool, "tool_group", "")` and
//! `getattr(tool, "tool_roles", ())`; a group and a definition through their
//! JSON dump. The functions that take the engine are in `deferral_engine.rs`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use protocore::contracts::tool_registry::{ToolGroup, tool_group_of};
use protocore::contracts::types::ToolDefinition;
use protocore::runtime::tool_deferral::{
    self as core, DeferralTool, HeldCall, PlanArgs, ToolDeferral,
};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyString, PyTuple};
use serde::de::DeserializeOwned;

use crate::bind::leaves::{add_function, facade_attr};
use crate::native_dataclass;
use crate::surface::namespace;
use crate::types::pydantic::json_from_py;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.tool_deferral";

native_dataclass!(
    PyToolDeferral,
    "ToolDeferral",
    "protocore.runtime.tool_deferral"
);

pub(super) fn read<T: DeserializeOwned>(model: &Bound<'_, PyAny>) -> PyResult<T> {
    let kwargs = PyDict::new(model.py());
    kwargs.set_item("mode", "json")?;
    let dumped = model.call_method("model_dump", (), Some(&kwargs))?;
    serde_json::from_value(json_from_py(&dumped)?)
        .map_err(|e| pyo3::exceptions::PyTypeError::new_err(e.to_string()))
}

fn strings(value: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    value.try_iter()?.map(|item| item?.extract()).collect()
}

fn discovers(tool: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = tool.py();
    let own = match tool.getattr("tool_roles") {
        Ok(own) => own,
        Err(_) => return Ok(false),
    };
    if !(own.is_instance_of::<PyTuple>()
        || own.is_instance_of::<PyList>()
        || own.is_instance_of::<PyFrozenSet>())
    {
        return Ok(false);
    }
    let role = facade_attr(py, "protocore.contracts.tool_roles", "ToolRole")?
        .getattr("discovers_tools")?;
    own.contains(role)
}

pub(super) fn tool_of(tool: &Bound<'_, PyAny>) -> PyResult<DeferralTool> {
    let own_group = match tool.getattr("tool_group") {
        Ok(group) if group.is_instance_of::<PyString>() => Some(group.extract::<String>()?),
        _ => None,
    };
    Ok(DeferralTool {
        name: tool.getattr("name")?.extract()?,
        own_group,
        discovers_tools: discovers(tool)?,
        definition: read(&tool.getattr("definition")?)?,
    })
}

fn tools_of(tools: &Bound<'_, PyAny>) -> PyResult<Vec<DeferralTool>> {
    tools.try_iter()?.map(|tool| tool_of(&tool?)).collect()
}

pub(super) fn groups_of(groups: &Bound<'_, PyAny>) -> PyResult<Vec<ToolGroup>> {
    groups.try_iter()?.map(|group| read(&group?)).collect()
}

fn definitions_of(definitions: &Bound<'_, PyAny>) -> PyResult<Vec<ToolDefinition>> {
    definitions.try_iter()?.map(|d| read(&d?)).collect()
}

/// `ToolDeferral(...)` of the crate's decision.
pub(super) fn deferral_object(
    py: Python<'_>,
    found: &ToolDeferral,
) -> PyResult<Py<PyToolDeferral>> {
    let pairs: Vec<Bound<'_, PyTuple>> = found
        .group_loads
        .iter()
        .map(|(group, load)| PyTuple::new(py, [group, load]))
        .collect::<PyResult<_>>()?;
    let values: Vec<Py<PyAny>> = vec![
        PyTuple::new(py, &found.deferred_groups)?
            .into_any()
            .unbind(),
        PyFrozenSet::new(py, &found.deferred_names)?
            .into_any()
            .unbind(),
        PyString::new(py, &found.catalogue).into_any().unbind(),
        PyTuple::new(py, &found.reasons)?.into_any().unbind(),
        PyTuple::new(py, pairs)?.into_any().unbind(),
        PyTuple::new(py, &found.ruled_groups)?.into_any().unbind(),
    ];
    Py::new(py, PyToolDeferral::of(values))
}

/// `_group_of(engine, name)`: the group of the registered tool `name`, or
/// `""` when no such tool is registered.
#[pyfunction]
fn _group_of(engine: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    let registry = engine.getattr("tools")?;
    let tool = registry.call_method1("get", (name,))?;
    if tool.is_none() {
        return Ok(String::new());
    }
    let groups = groups_of(&registry.call_method0("tool_groups")?)?;
    let own = match tool.getattr("tool_group") {
        Ok(group) if group.is_instance_of::<PyString>() => Some(group.extract::<String>()?),
        _ => None,
    };
    Ok(tool_group_of(
        &tool.getattr("name")?.extract::<String>()?,
        own.as_deref(),
        &groups,
    ))
}

/// The decision a `ToolDeferral` object holds.
pub(super) fn decision_of(decision: &Bound<'_, PyToolDeferral>) -> PyResult<ToolDeferral> {
    let py = decision.py();
    let this = decision.get();
    let mut group_loads = Vec::new();
    for pair in this.field(py, "group_loads").try_iter()? {
        let pair = pair?;
        group_loads.push((pair.get_item(0)?.extract()?, pair.get_item(1)?.extract()?));
    }
    Ok(ToolDeferral {
        deferred_groups: strings(&this.field(py, "deferred_groups"))?,
        deferred_names: strings(&this.field(py, "deferred_names"))?
            .into_iter()
            .collect(),
        catalogue: this.field(py, "catalogue").extract()?,
        reasons: strings(&this.field(py, "reasons"))?,
        group_loads,
        ruled_groups: strings(&this.field(py, "ruled_groups"))?,
    })
}

/// `tool_group_states(decision, advertised, engine)`: each group's load mode
/// and state on one request, reading the engine's context manager and
/// registry as the reference does.
#[pyfunction]
fn tool_group_states<'py>(
    decision: &Bound<'py, PyAny>,
    advertised: &Bound<'py, PyAny>,
    engine: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let py = decision.py();
    if decision.is_none() {
        return Ok(PyList::empty(py));
    }
    let found = decision_of(decision.cast::<PyToolDeferral>()?)?;
    let names: HashSet<String> = strings(advertised)?.into_iter().collect();
    let mut loaded_groups: HashSet<String> = HashSet::new();
    let discovered = engine
        .getattr("context_manager")?
        .call_method0("discovered_tool_names")?;
    for name in strings(&discovered)? {
        if names.contains(&name) {
            loaded_groups.insert(_group_of(engine, &name)?);
        }
    }
    let states = PyList::empty(py);
    for (name, load, state) in core::group_states(Some(&found), &loaded_groups) {
        let entry = PyDict::new(py);
        entry.set_item("name", name)?;
        entry.set_item("load", load)?;
        entry.set_item("state", state)?;
        states.append(entry)?;
    }
    Ok(states)
}

/// `tool_rules_scope(tenant_id, session_id=None)`.
#[pyfunction]
#[pyo3(signature = (tenant_id, session_id=None))]
fn tool_rules_scope(tenant_id: &str, session_id: Option<&str>) -> String {
    core::tool_rules_scope(tenant_id, session_id)
}

/// `tool_rules_mark(scope, key="")`.
#[pyfunction]
#[pyo3(signature = (scope, key=""))]
fn tool_rules_mark(scope: &str, key: &str) -> String {
    core::tool_rules_mark(scope, key)
}

/// `discovery_tool_names(tools, roles)`.
#[pyfunction]
fn discovery_tool_names<'py>(
    tools: &Bound<'py, PyAny>,
    roles: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let py = tools.py();
    let role = facade_attr(py, "protocore.contracts.tool_roles", "ToolRole")?
        .getattr("discovers_tools")?;
    let declared: BTreeSet<String> = strings(&roles.call_method1("names_with", (role,))?)?
        .into_iter()
        .collect();
    PyFrozenSet::new(py, core::discovery_tool_names(&tools_of(tools)?, &declared))
}

/// `group_load_overflow(rc, advertised, adding)`.
#[pyfunction]
fn group_load_overflow(
    rc: &Bound<'_, PyAny>,
    advertised: &Bound<'_, PyAny>,
    adding: &Bound<'_, PyAny>,
) -> PyResult<&'static str> {
    let rc = snapshot_of(rc)?;
    Ok(core::group_load_overflow(
        &rc,
        &definitions_of(advertised)?,
        &definitions_of(adding)?,
    ))
}

/// `plan_tool_deferral(*, tools, groups, protected, discovery_names, rc, ...)`.
#[pyfunction]
#[pyo3(signature = (*, tools, groups, protected, discovery_names, rc, restored=None,
                    restored_reasons=None, loads=None, loaded=None, ruled=None, mark=""))]
#[allow(clippy::too_many_arguments)]
fn plan_tool_deferral(
    py: Python<'_>,
    tools: &Bound<'_, PyAny>,
    groups: &Bound<'_, PyAny>,
    protected: &Bound<'_, PyAny>,
    discovery_names: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    restored: Option<&Bound<'_, PyAny>>,
    restored_reasons: Option<&Bound<'_, PyAny>>,
    loads: Option<&Bound<'_, PyAny>>,
    loaded: Option<&Bound<'_, PyAny>>,
    ruled: Option<&Bound<'_, PyAny>>,
    mark: &str,
) -> PyResult<Py<PyToolDeferral>> {
    let tools = tools_of(tools)?;
    let groups = groups_of(groups)?;
    let rc = snapshot_of(rc)?;
    let protected: BTreeSet<String> = strings(protected)?.into_iter().collect();
    let discovery: BTreeSet<String> = strings(discovery_names)?.into_iter().collect();
    let some = |value: Option<&Bound<'_, PyAny>>| -> PyResult<Option<Vec<String>>> {
        match value {
            Some(value) if !value.is_none() => Ok(Some(strings(value)?)),
            _ => Ok(None),
        }
    };
    let restored = some(restored)?;
    let reasons = some(restored_reasons)?;
    let loads: Option<BTreeMap<String, String>> = match loads {
        Some(loads) if !loads.is_none() => Some(
            loads
                .call_method0("items")?
                .try_iter()?
                .map(|pair| {
                    let pair = pair?;
                    Ok((
                        pair.get_item(0)?.extract::<String>()?,
                        pair.get_item(1)?.str()?.to_string(),
                    ))
                })
                .collect::<PyResult<_>>()?,
        ),
        _ => None,
    };
    let loaded = some(loaded)?.unwrap_or_default();
    let ruled = some(ruled)?.unwrap_or_default();
    let found = core::plan_tool_deferral(
        &tools,
        &groups,
        &rc,
        &PlanArgs {
            protected: &protected,
            discovery_names: &discovery,
            restored: restored.as_deref(),
            restored_reasons: reasons.as_deref(),
            loads: loads.as_ref(),
            loaded: &loaded,
            ruled: &ruled,
            mark,
        },
    );
    deferral_object(py, &found)
}

/// `render_tool_catalogue(deferred, declared, *, discovery_tool, max_listed_names, rules=None, mark="")`.
#[pyfunction]
#[pyo3(signature = (deferred, declared, *, discovery_tool, max_listed_names, rules=None, mark=""))]
fn render_tool_catalogue(
    deferred: &Bound<'_, PyDict>,
    declared: &Bound<'_, PyAny>,
    discovery_tool: &str,
    max_listed_names: i64,
    rules: Option<&Bound<'_, PyAny>>,
    mark: &str,
) -> PyResult<String> {
    let mut held: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, names) in deferred.iter() {
        held.insert(name.extract()?, strings(&names)?);
    }
    let mut groups: Vec<ToolGroup> = Vec::new();
    for pair in declared.call_method0("items")?.try_iter()? {
        let pair = pair?;
        let mut group: ToolGroup = read(&pair.get_item(1)?)?;
        // The reference looks a group up by the key it is filed under.
        group.name = pair.get_item(0)?.extract()?;
        groups.push(group);
    }
    let by_name: HashMap<&str, &ToolGroup> = groups
        .iter()
        .map(|group| (group.name.as_str(), group))
        .collect();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    if let Some(rules) = rules.filter(|rules| !rules.is_none()) {
        for pair in rules.call_method0("items")?.try_iter()? {
            let pair = pair?;
            texts.insert(pair.get_item(0)?.extract()?, pair.get_item(1)?.extract()?);
        }
    }
    Ok(core::render_tool_catalogue(
        &held,
        &by_name,
        discovery_tool,
        max_listed_names,
        &texts,
        mark,
    ))
}

/// `held_call_text(name, group, *, rules, signature, loaded, first, mark="", unloaded=(), discovery_tool="")`.
#[pyfunction]
#[pyo3(signature = (name, group, *, rules, signature, loaded, first, mark="", unloaded=None,
                    discovery_tool=""))]
#[allow(clippy::too_many_arguments)]
fn held_call_text(
    name: &str,
    group: &str,
    rules: &str,
    signature: &str,
    loaded: &Bound<'_, PyAny>,
    first: bool,
    mark: &str,
    unloaded: Option<&Bound<'_, PyAny>>,
    discovery_tool: &str,
) -> PyResult<String> {
    let loaded = strings(loaded)?;
    let unloaded = match unloaded {
        Some(unloaded) => strings(unloaded)?,
        None => Vec::new(),
    };
    Ok(core::held_call_text(
        name,
        group,
        &HeldCall {
            rules,
            signature,
            loaded: &loaded,
            first,
            mark,
            unloaded: &unloaded,
            discovery_tool,
        },
    ))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add("GROUP_LOAD_VIAS", PyTuple::new(py, core::GROUP_LOAD_VIAS)?)?;
    ns.add("_CATALOGUE_ADVICE", core::CATALOGUE_ADVICE)?;
    ns.add("_CONNECTED_GROUPS_LEAD", core::CONNECTED_GROUPS_LEAD)?;
    ns.add("_RULES_MARK_NOTE", core::RULES_MARK_NOTE)?;
    ns.add_class::<PyToolDeferral>()?;
    ns.add(
        "NO_DEFERRAL",
        deferral_object(py, &ToolDeferral::default())?,
    )?;
    for function in [
        wrap_pyfunction!(tool_rules_scope, &ns)?,
        wrap_pyfunction!(tool_rules_mark, &ns)?,
        wrap_pyfunction!(discovery_tool_names, &ns)?,
        wrap_pyfunction!(group_load_overflow, &ns)?,
        wrap_pyfunction!(plan_tool_deferral, &ns)?,
        wrap_pyfunction!(render_tool_catalogue, &ns)?,
        wrap_pyfunction!(held_call_text, &ns)?,
        wrap_pyfunction!(tool_group_states, &ns)?,
        wrap_pyfunction!(_group_of, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    super::deferral_engine::register(m)?;
    Ok(())
}
