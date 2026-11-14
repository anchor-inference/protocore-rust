// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ToolSearchTool` (`protocore.tools.tool_search`) and its two module
//! helpers.
//!
//! The tool ranks and reports; it holds a registry (any `IToolRegistry`, the
//! host's or the crate's) and reads the run's policy, the names advertised
//! and the rules already given off the `ToolContext`. It is a Python class
//! with native methods (`native_class.rs`), so a host can subclass it as it
//! can the pin's. Its `invoke` awaits nothing: the coroutine runs the whole
//! search on its first step.
//!
//! The wording the model reads, the order of the lines and the cut-offs are
//! the reference's, written once here; the stems of a query are ranked by
//! the registry, not by this module.

use std::collections::BTreeMap;

use protocore::contracts::tool_registry as keys;
use protocore::tools::tool_search as core;
use pyo3::exceptions::{PyAttributeError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PySet, PyString, PyTuple, PyType};

use super::ask_user::definition_from_schema;
use super::native_class::{ClassBody, MethodBody};
use super::script::{Next, Script};
use super::tool_search::{_advertised, _allowlist, _loaded_header, _non_negative, _positive};
use crate::bind::adapters::asyncdef::{AsyncMethod, Kind};
use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.tools.tool_search";
const REGISTRY: &str = "protocore.contracts.tool_registry";
const TYPES: &str = "protocore.contracts.types";

type Obj = Py<PyAny>;
type Strs = Vec<String>;
/// A group, its tools, and why they do not fit (`too_large`).
type TooLarge = (String, Strs, String);

fn read_metadata<'py>(
    context: &Bound<'py, PyAny>,
    key: &str,
    default: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let function = facade_attr(context.py(), "protocore.contracts.tools", "read_metadata")?;
    match default {
        Some(default) => function.call1((context, key, default)),
        None => function.call1((context, key)),
    }
}

fn text_of(value: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(value.str()?.to_string())
}

fn repr_of(py: Python<'_>, text: &str) -> PyResult<String> {
    Ok(PyString::new(py, text).repr()?.to_string())
}

fn str_method(text: &str, py: Python<'_>, method: &str) -> PyResult<String> {
    PyString::new(py, text).call_method0(method)?.extract()
}

/// `getattr(obj, name, None)`.
fn attr_or_none<'py>(obj: &Bound<'py, PyAny>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    match obj.getattr(name) {
        Ok(value) => Ok(value),
        Err(error) if error.is_instance_of::<PyAttributeError>(obj.py()) => {
            Ok(obj.py().None().into_bound(obj.py()))
        }
        Err(error) => Err(error),
    }
}

fn tool_result<'py>(
    py: Python<'py>,
    call_id: &str,
    content: &str,
    is_error: bool,
    metadata: Bound<'py, PyDict>,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("tool_call_id", call_id)?;
    kwargs.set_item("content", content)?;
    if is_error {
        kwargs.set_item("is_error", true)?;
    }
    kwargs.set_item("metadata", metadata)?;
    facade_attr(py, TYPES, "ToolResult")?.call((), Some(&kwargs))
}

/// `_discovers_tools(tool)`.
#[pyfunction]
pub(super) fn _discovers_tools(tool: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = tool.py();
    let roles = match tool.getattr("tool_roles") {
        Ok(roles) => roles,
        Err(error) if error.is_instance_of::<PyAttributeError>(py) => PyTuple::empty(py).into_any(),
        Err(error) => return Err(error),
    };
    let is_collection = roles.is_instance_of::<PyTuple>()
        || roles.is_instance_of::<PyFrozenSet>()
        || roles.is_instance_of::<PyList>();
    if !is_collection {
        return Ok(false);
    }
    let role = facade_attr(py, "protocore.contracts.tool_roles", "ToolRole")?
        .getattr("discovers_tools")?;
    roles.contains(role)
}

/// `_retrieval_settings(rc)`: the run's ranking settings, or `None`.
#[pyfunction]
pub(super) fn _retrieval_settings<'py>(rc: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = rc.py();
    if rc.is_none() {
        return Ok(py.None().into_bound(py));
    }
    match facade_attr(
        py,
        "protocore.contracts.tool_retrieval",
        "RetrievalSettings",
    )?
    .call_method1("from_constants", (rc,))
    {
        Ok(settings) => Ok(settings),
        Err(error) if error.is_instance_of::<PyAttributeError>(py) => Ok(py.None().into_bound(py)),
        Err(error) => Err(error),
    }
}

// ---- the methods -------------------------------------------------------------

fn tool_name<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    Ok(slf.getattr("name_")?.unbind())
}

fn tool_definition<'py>(
    slf: &Bound<'py, PyAny>,
    _args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let model = facade_attr(py, MODULE, "ToolSearchInput")?;
    let schema = model.call_method0("model_json_schema")?;
    Ok(definition_from_schema(
        py,
        &slf.getattr("name_")?,
        &slf.getattr("description_")?,
        &schema,
    )?
    .unbind())
}

fn init<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    crate::types::interpreter::check_method_call(
        py,
        "ToolSearchTool.__init__",
        "self, registry",
        args,
        kwargs,
    )?;
    let mut registry = args.iter().next();
    if args.len() > 1 {
        return Err(PyTypeError::new_err(format!(
            "ToolSearchTool.__init__() takes 2 positional arguments but {} were given",
            args.len() + 1
        )));
    }
    if let Some(kwargs) = kwargs {
        for (key, value) in kwargs.iter() {
            if text_of(&key)? != "registry" {
                return Err(crate::types::interpreter::unexpected_keyword(
                    py,
                    "ToolSearchTool.__init__",
                    ["self", "registry"],
                    &text_of(&key)?,
                ));
            }
            if registry.is_some() {
                return Err(PyTypeError::new_err(
                    "ToolSearchTool.__init__() got multiple values for argument 'registry'",
                ));
            }
            registry = Some(value);
        }
    }
    let registry = registry.ok_or_else(|| {
        PyTypeError::new_err(
            "ToolSearchTool.__init__() missing 1 required positional argument: 'registry'",
        )
    })?;
    slf.setattr("_registry", registry)?;
    Ok(py.None())
}

/// The positional arguments of a method with `min..=max` of them.
fn arguments<'py>(
    method: &str,
    args: &Bound<'py, PyTuple>,
    min: usize,
    max: usize,
) -> PyResult<Vec<Bound<'py, PyAny>>> {
    if args.len() < min || args.len() > max {
        return Err(PyTypeError::new_err(format!(
            "ToolSearchTool.{method}() takes from {} to {} positional arguments but {} were given",
            min + 1,
            max + 1,
            args.len() + 1
        )));
    }
    Ok(args.iter().collect())
}

fn registry_of<'py>(slf: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    slf.getattr("_registry")
}

fn names_of(items: &Bound<'_, PyAny>) -> PyResult<Strs> {
    items
        .try_iter()?
        .map(|item| text_of(&item?))
        .collect::<PyResult<_>>()
}

/// `_within_allowlist(policy, allowlist)`.
fn within_allowlist<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let [policy, allowlist] = <[_; 2]>::try_from(arguments("_within_allowlist", args, 2, 2)?)
        .map_err(|_| PyTypeError::new_err("arguments"))?;
    if allowlist.is_none() {
        return Ok(policy.unbind());
    }
    let outside = PySet::empty(py)?;
    for tool in registry_of(slf)?.call_method0("list_all")?.try_iter()? {
        let name = tool?.getattr("name")?;
        if !allowlist.contains(&name)? {
            outside.add(name)?;
        }
    }
    let blocked = py
        .get_type::<PySet>()
        .call1((policy.getattr("blocked")?,))?;
    let fresh = outside.call_method1("difference", (&blocked,))?;
    if !fresh.is_truthy()? {
        return Ok(policy.unbind());
    }
    let merged = blocked.call_method1("union", (&outside,))?;
    let update = PyDict::new(py);
    update.set_item("blocked", merged)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("update", update)?;
    Ok(policy
        .call_method("model_copy", (), Some(&kwargs))?
        .unbind())
}

/// `_admitted(policy)`: name to tool, the discovery tools left out.
fn admitted_of<'py>(
    slf: &Bound<'py, PyAny>,
    policy: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let py = slf.py();
    let admits = facade_attr(py, REGISTRY, "policy_admits")?;
    let admitted = PyDict::new(py);
    for tool in registry_of(slf)?.call_method0("list_all")?.try_iter()? {
        let tool = tool?;
        let name = tool.getattr("name")?;
        if admits.call1((policy, &name))?.is_truthy()? && !_discovers_tools(&tool)? {
            admitted.set_item(name, tool)?;
        }
    }
    Ok(admitted)
}

fn admitted<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let [policy] = <[_; 1]>::try_from(arguments("_admitted", args, 1, 1)?)
        .map_err(|_| PyTypeError::new_err("arguments"))?;
    Ok(admitted_of(slf, &policy)?.into_any().unbind())
}

/// Each group with an admitted tool, and its tools by name, in the order the
/// groups were first met over the sorted names.
fn group_members_of(
    slf: &Bound<'_, PyAny>,
    admitted: &Bound<'_, PyDict>,
) -> PyResult<Vec<(String, Strs)>> {
    let py = slf.py();
    let declared = registry_of(slf)?.call_method0("tool_groups")?;
    let group_of = facade_attr(py, REGISTRY, "tool_group_of")?;
    let mut names: Strs = names_of(admitted.as_any())?;
    names.sort();
    let mut members: Vec<(String, Strs)> = Vec::new();
    for name in names {
        let tool = admitted
            .get_item(&name)?
            .ok_or_else(|| PyTypeError::new_err("admitted tool vanished"))?;
        let group = group_of.call1((tool, &declared))?;
        if !group.is_truthy()? {
            continue;
        }
        let group = text_of(&group)?;
        match members.iter_mut().find(|(seen, _)| *seen == group) {
            Some((_, tools)) => tools.push(name),
            None => members.push((group, vec![name])),
        }
    }
    Ok(members)
}

fn members_object<'py>(
    py: Python<'py>,
    members: &[(String, Strs)],
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    for (group, tools) in members {
        dict.set_item(group, PyList::new(py, tools)?)?;
    }
    Ok(dict)
}

fn group_members<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let [admitted] = <[_; 1]>::try_from(arguments("_group_members", args, 1, 1)?)
        .map_err(|_| PyTypeError::new_err("arguments"))?;
    let members = group_members_of(slf, admitted.cast::<PyDict>()?)?;
    Ok(members_object(slf.py(), &members)?.into_any().unbind())
}

/// `_rules(admitted, loaded, advertised, given)`: `(group, instructions)`
/// of each loaded tool's group not yet given its rules.
fn rules<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let [admitted, loaded, advertised, given] =
        <[_; 4]>::try_from(arguments("_rules", args, 4, 4)?)
            .map_err(|_| PyTypeError::new_err("arguments"))?;
    let group_of = facade_attr(py, REGISTRY, "tool_group_of")?;
    let declared = PyDict::new(py);
    for group in registry_of(slf)?.call_method0("tool_groups")?.try_iter()? {
        let group = group?;
        declared.set_item(group.getattr("name")?, group)?;
    }
    let declared_list = declared.call_method0("values")?;
    let owed = PyList::empty(py);
    for name in loaded.try_iter()? {
        let name = name?;
        if given.is_none() && !advertised.is_none() && advertised.contains(&name)? {
            continue;
        }
        let tool = admitted.get_item(&name)?;
        let group = group_of.call1((
            tool,
            PyList::new(py, declared_list.try_iter()?.collect::<PyResult<Vec<_>>>()?)?,
        ))?;
        let declaration = declared.get_item(&group)?;
        let Some(declaration) = declaration else {
            continue;
        };
        if !declaration.getattr("instructions")?.is_truthy()?
            || (!given.is_none() && given.contains(&group)?)
        {
            continue;
        }
        let mut seen_already = false;
        for pair in owed.iter() {
            if pair.get_item(0)?.eq(&group)? {
                seen_already = true;
                break;
            }
        }
        if seen_already {
            continue;
        }
        owed.append(PyTuple::new(
            py,
            [group, declaration.getattr("instructions")?],
        )?)?;
    }
    Ok(owed.into_any().unbind())
}

/// `_overflow(rc, advertised, adding)`.
fn overflow<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let [rc, advertised, adding] = <[_; 3]>::try_from(arguments("_overflow", args, 3, 3)?)
        .map_err(|_| PyTypeError::new_err("arguments"))?;
    let loop_constants = facade_attr(py, "protocore.contracts.runtime_constants", "LoopConstants")?;
    if advertised.is_none() || !rc.is_instance(&loop_constants)? {
        return Ok(PyString::new(py, "").into_any().unbind());
    }
    let registry = registry_of(slf)?;
    let mut sorted: Strs = names_of(&advertised)?;
    sorted.sort();
    let on_surface = PyList::empty(py);
    for name in sorted {
        let tool = registry.call_method1("get", (name,))?;
        if !tool.is_none() {
            on_surface.append(tool.getattr("definition")?)?;
        }
    }
    let adding_definitions = PyList::empty(py);
    for tool in adding.try_iter()? {
        adding_definitions.append(tool?.getattr("definition")?)?;
    }
    Ok(
        facade_attr(py, "protocore.runtime.tool_deferral", "group_load_overflow")?
            .call1((rc, on_surface, adding_definitions))?
            .unbind(),
    )
}

fn tool_line<'py>(py: Python<'py>, definition: &Bound<'py, PyAny>) -> PyResult<String> {
    text_of(
        &facade_attr(py, "protocore.runtime.tool_retrieval", "tool_line")?.call1((definition,))?,
    )
}

/// `_select(call_id, names, groups, policy, rc, advertised, given, mark,
/// pending=frozenset())`.
fn select<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let given_args = arguments("_select", args, 8, 9)?;
    let call_id = text_of(&given_args[0])?;
    let names = names_of(&given_args[1])?;
    let groups = names_of(&given_args[2])?;
    let policy = &given_args[3];
    let rc = &given_args[4];
    let advertised_object = &given_args[5];
    let given = &given_args[6];
    let mark = text_of(&given_args[7])?;
    let pending: Strs = match given_args.get(8) {
        Some(pending) => names_of(pending)?,
        None => Vec::new(),
    };
    let advertised: Option<Strs> = if advertised_object.is_none() {
        None
    } else {
        Some(names_of(advertised_object)?)
    };

    let admitted = admitted_of(slf, policy)?;
    let mut by_folded: BTreeMap<String, String> = BTreeMap::new();
    for name in names_of(admitted.as_any())? {
        by_folded.insert(str_method(&name, py, "casefold")?, name);
    }
    let mut loaded: Strs = Vec::new();
    let mut missing: Strs = Vec::new();
    let mut whole: Strs = Vec::new();
    let mut missing_groups: Strs = Vec::new();
    let mut too_large: Vec<TooLarge> = Vec::new();
    if !groups.is_empty() {
        let members = group_members_of(slf, &admitted)?;
        let mut groups_by_folded: BTreeMap<String, String> = BTreeMap::new();
        for (name, _) in &members {
            groups_by_folded.insert(str_method(name, py, "casefold")?, name.clone());
        }
        for requested in &groups {
            let group = if members.iter().any(|(name, _)| name == requested) {
                Some(requested.clone())
            } else {
                groups_by_folded
                    .get(&str_method(requested, py, "casefold")?)
                    .cloned()
            };
            let Some(group) = group else {
                missing_groups.push(requested.clone());
                continue;
            };
            if whole.contains(&group) || too_large.iter().any(|(seen, _, _)| *seen == group) {
                continue;
            }
            let tools_of_group = members
                .iter()
                .find(|(name, _)| *name == group)
                .map(|(_, tools)| tools.clone())
                .unwrap_or_default();
            let surface: Option<Strs> = advertised.as_ref().map(|names| {
                let mut surface = names.clone();
                surface.extend(pending.iter().cloned());
                surface.extend(loaded.iter().cloned());
                surface
            });
            let adding = PyList::empty(py);
            for name in &tools_of_group {
                if surface.as_ref().is_none_or(|names| !names.contains(name)) {
                    adding.append(admitted.get_item(name)?)?;
                }
            }
            let surface_object: Bound<'_, PyAny> = match &surface {
                None => py.None().into_bound(py),
                Some(names) => PyFrozenSet::new(py, names)?.into_any(),
            };
            let reason = text_of(&slf.call_method1("_overflow", (rc, surface_object, adding))?)?;
            if !reason.is_empty() {
                too_large.push((group, tools_of_group, reason));
                continue;
            }
            whole.push(group);
            for name in tools_of_group {
                if !loaded.contains(&name) {
                    loaded.push(name);
                }
            }
        }
    }
    for requested in &names {
        let actual = if admitted.contains(requested)? {
            Some(requested.clone())
        } else {
            by_folded
                .get(&str_method(requested, py, "casefold")?)
                .cloned()
        };
        match actual {
            None => missing.push(requested.clone()),
            Some(actual) if !loaded.contains(&actual) => loaded.push(actual),
            Some(_) => {}
        }
    }
    let mut lines = _loaded_header(loaded.clone(), advertised_object)?;
    let max_results = _positive(
        &attr_or_none(rc, "tool_search_max_results")?,
        core::DEFAULT_MAX_RESULTS,
    )? as usize;
    let definition_of = |name: &str| -> PyResult<Bound<'py, PyAny>> {
        admitted
            .get_item(name)?
            .ok_or_else(|| PyTypeError::new_err("admitted tool vanished"))?
            .getattr("definition")
    };
    for (group, group_members, reason) in &too_large {
        let wall = if reason == "count" {
            "the provider's limit on the number of tools"
        } else {
            "the budget for tool definitions"
        };
        lines.push(String::new());
        lines.push(format!(
            "The {group} group ({} tools) is not loaded: with the tools already in your list it would be over {wall}. Load the ones you need with 'select:' and their exact names:",
            group_members.len()
        ));
        for name in group_members.iter().take(max_results) {
            lines.push(tool_line(py, &definition_of(name)?)?);
        }
        if group_members.len() > max_results {
            lines.push(format!(
                "... and {} more; describe what you need to find them.",
                group_members.len() - max_results
            ));
        }
    }
    for requested in &missing_groups {
        let mut available: Strs = group_members_of(slf, &admitted)?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        available.sort();
        let available = available.join(", ");
        let requested = repr_of(py, requested)?;
        if available.is_empty() {
            lines.push(format!("No tool group named {requested}."));
        } else {
            lines.push(format!(
                "No tool group named {requested}. Groups: {available}."
            ));
        }
    }
    for requested in &missing {
        let folded_names = PyList::new(py, by_folded.keys())?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("n", core::SUGGESTIONS)?;
        kwargs.set_item("cutoff", core::SUGGESTION_CUTOFF)?;
        let close = py.import("difflib")?.getattr("get_close_matches")?.call(
            (str_method(requested, py, "casefold")?, folded_names),
            Some(&kwargs),
        )?;
        let close = names_of(&close)?;
        let shown = repr_of(py, requested)?;
        if close.is_empty() {
            lines.push(format!(
                "No tool named {shown}; describe what you need instead."
            ));
        } else {
            let nearest: Strs = close
                .iter()
                .filter_map(|name| by_folded.get(name).cloned())
                .collect();
            lines.push(format!(
                "No tool named {shown}. Closest: {}.",
                nearest.join(", ")
            ));
        }
    }
    if !loaded.is_empty() {
        lines.push(String::new());
        for name in &loaded {
            lines.push(tool_line(py, &definition_of(name)?)?);
        }
    }
    let owed = slf.call_method1(
        "_rules",
        (
            &admitted,
            PyList::new(py, &loaded)?,
            advertised_object,
            given,
        ),
    )?;
    let mut owed_groups: Strs = Vec::new();
    let group_rules_text = facade_attr(py, REGISTRY, "group_rules_text")?;
    for pair in owed.try_iter()? {
        let pair = pair?;
        let group = pair.get_item(0)?;
        lines.push(String::new());
        lines.push(text_of(&group_rules_text.call1((
            &group,
            pair.get_item(1)?,
            &mark,
        ))?)?);
        owed_groups.push(text_of(&group)?);
    }
    let metadata = PyDict::new(py);
    metadata.set_item(keys::TOOLS_LOADED_METADATA_KEY, PyList::new(py, &loaded)?)?;
    metadata.set_item(
        keys::TOOL_GROUPS_LOADED_METADATA_KEY,
        PyList::new(py, &whole)?,
    )?;
    metadata.set_item(
        keys::TOOL_GROUP_RULES_METADATA_KEY,
        PyList::new(py, &owed_groups)?,
    )?;
    metadata.set_item("matches", PyList::new(py, &loaded)?)?;
    metadata.set_item("load_via", "select")?;
    Ok(tool_result(py, &call_id, &lines.join("\n"), false, metadata)?.unbind())
}

/// `_search(call_id, query, policy, rc, advertised, given, mark)`.
fn search<'py>(
    slf: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    _kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Obj> {
    let py = slf.py();
    let given_args = arguments("_search", args, 7, 7)?;
    let call_id = text_of(&given_args[0])?;
    let query = &given_args[1];
    let policy = &given_args[2];
    let rc = &given_args[3];
    let advertised = &given_args[4];
    let given = &given_args[5];
    let mark = text_of(&given_args[6])?;
    let max_results = _positive(
        &attr_or_none(rc, "tool_search_max_results")?,
        core::DEFAULT_MAX_RESULTS,
    )?;
    let autoload = _non_negative(
        &attr_or_none(rc, "tool_search_autoload_count")?,
        core::DEFAULT_AUTOLOAD,
    )? as usize;
    let retrieval = _retrieval_settings(rc)?;
    let registry = registry_of(slf)?;
    let mut discovery = 0i64;
    for tool in registry.call_method0("list_all")?.try_iter()? {
        if _discovers_tools(&tool?)? {
            discovery += 1;
        }
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("top_k", max_results + discovery)?;
    kwargs.set_item("policy", policy)?;
    kwargs.set_item("retrieval", retrieval)?;
    let found = registry.call_method("search", (query,), Some(&kwargs))?;
    let mut hits: Vec<Bound<'py, PyAny>> = Vec::new();
    for tool in found.try_iter()? {
        let tool = tool?;
        if !_discovers_tools(&tool)? {
            hits.push(tool);
        }
    }
    hits.truncate(max_results as usize);
    let hit_names = hits
        .iter()
        .map(|tool| text_of(&tool.getattr("name")?))
        .collect::<PyResult<Strs>>()?;
    let loaded: Strs = hit_names.iter().take(autoload).cloned().collect();
    let admitted = PyDict::new(py);
    for tool in &hits {
        admitted.set_item(tool.getattr("name")?, tool)?;
    }
    let owed = slf.call_method1(
        "_rules",
        (&admitted, PyList::new(py, &loaded)?, advertised, given),
    )?;
    let owed: Vec<(Bound<'py, PyAny>, Bound<'py, PyAny>)> = owed
        .try_iter()?
        .map(|pair| {
            let pair = pair?;
            Ok((pair.get_item(0)?, pair.get_item(1)?))
        })
        .collect::<PyResult<_>>()?;
    let content = if hits.is_empty() {
        format!(
            "No tool matches {}. Try other words, or 'select:' with a name from the list of available tools.",
            query.repr()?
        )
    } else {
        let mut lines = _loaded_header(loaded.clone(), advertised)?;
        lines.push(String::new());
        lines.push("Matches, best first:".to_owned());
        for tool in &hits {
            lines.push(tool_line(py, &tool.getattr("definition")?)?);
        }
        if hits.len() > loaded.len() {
            lines.push(String::new());
            lines.push("Load any other match with 'select:' and its name.".to_owned());
        }
        let group_rules_text = facade_attr(py, REGISTRY, "group_rules_text")?;
        for (group, instructions) in &owed {
            lines.push(String::new());
            lines.push(text_of(&group_rules_text.call1((
                group,
                instructions,
                &mark,
            ))?)?);
        }
        lines.join("\n")
    };
    let metadata = PyDict::new(py);
    metadata.set_item(keys::TOOLS_LOADED_METADATA_KEY, PyList::new(py, &loaded)?)?;
    metadata.set_item(
        keys::TOOL_GROUP_RULES_METADATA_KEY,
        owed.iter()
            .map(|(group, _)| group.clone())
            .collect::<Vec<_>>(),
    )?;
    metadata.set_item("matches", PyList::new(py, &hit_names)?)?;
    metadata.set_item("load_via", "search")?;
    Ok(tool_result(py, &call_id, &content, false, metadata)?.unbind())
}

/// `async def invoke(context, arguments)`.
fn invoke(instance: &Bound<'_, PyAny>, arguments: &Bound<'_, PyDict>) -> PyResult<Obj> {
    let py = instance.py();
    let tool = instance.clone().unbind();
    let context = arguments
        .get_item("context")?
        .ok_or_else(|| PyTypeError::new_err("invoke() missing the argument 'context'"))?
        .unbind();
    let given = arguments
        .get_item("arguments")?
        .ok_or_else(|| PyTypeError::new_err("invoke() missing the argument 'arguments'"))?
        .unbind();
    Script::coroutine(py, "ToolSearchTool.invoke", move |py| {
        run(py, tool.bind(py), context.bind(py), given.bind(py)).map(Next::Done)
    })
}

fn optional<'py>(py: Python<'py>, value: Option<Bound<'py, PyFrozenSet>>) -> Bound<'py, PyAny> {
    value.map_or_else(|| py.None().into_bound(py), Bound::into_any)
}

fn run(
    py: Python<'_>,
    tool: &Bound<'_, PyAny>,
    context: &Bound<'_, PyAny>,
    arguments: &Bound<'_, PyAny>,
) -> PyResult<Obj> {
    let payload =
        facade_attr(py, MODULE, "ToolSearchInput")?.call_method1("model_validate", (arguments,))?;
    let raw_call_id = read_metadata(
        context,
        "tool_call_id",
        Some(PyString::new(py, "").into_any()),
    )?;
    let call_id = if raw_call_id.is_truthy()? {
        text_of(&raw_call_id)?
    } else {
        String::new()
    };
    let raw_policy = read_metadata(context, keys::TOOL_VISIBILITY_POLICY_METADATA_KEY, None)?;
    let policy_class = facade_attr(py, REGISTRY, "ToolVisibilityPolicy")?;
    if !raw_policy.is_instance(&policy_class)? {
        let metadata = PyDict::new(py);
        metadata.set_item(keys::TOOLS_LOADED_METADATA_KEY, PyList::empty(py))?;
        metadata.set_item("matches", PyList::empty(py))?;
        return Ok(tool_result(
            py,
            &call_id,
            "Tool search is not available here: nothing says which tools this run may use.",
            true,
            metadata,
        )?
        .unbind());
    }
    let allowlist = _allowlist(&read_metadata(
        context,
        keys::TOOL_ALLOWLIST_METADATA_KEY,
        None,
    )?)?;
    let policy = tool.call_method1(
        "_within_allowlist",
        (
            &raw_policy,
            allowlist.map_or_else(|| py.None().into_bound(py), Bound::into_any),
        ),
    )?;
    let run_state = context.getattr("run_state")?;
    let rc = if run_state.is_none() {
        py.None().into_bound(py)
    } else {
        run_state.getattr("rc")?
    };
    let advertised = optional(
        py,
        _advertised(&read_metadata(
            context,
            keys::ADVERTISED_TOOLS_METADATA_KEY,
            None,
        )?)?,
    );
    let pending = optional(
        py,
        _advertised(&read_metadata(
            context,
            keys::TOOLS_LOADED_THIS_STEP_METADATA_KEY,
            None,
        )?)?,
    );
    let given = optional(
        py,
        _advertised(&read_metadata(
            context,
            keys::TOOL_GROUP_RULES_GIVEN_METADATA_KEY,
            None,
        )?)?,
    );
    let raw_mark = read_metadata(
        context,
        keys::TOOL_GROUP_RULES_MARK_METADATA_KEY,
        Some(PyString::new(py, "").into_any()),
    )?;
    let mark = if raw_mark.is_instance_of::<PyString>() {
        raw_mark
    } else {
        PyString::new(py, "").into_any()
    };
    let query = payload.getattr("query")?.call_method0("strip")?;
    let query_text: String = query.extract()?;
    let mut entries = names_of(&payload.getattr("select")?)?;
    let prefix_length = core::SELECT_PREFIX.chars().count();
    let head: String = query_text.chars().take(prefix_length).collect();
    if str_method(&head, py, "lower")? == core::SELECT_PREFIX {
        let rest: String = query_text.chars().skip(prefix_length).collect();
        for name in rest.split(',') {
            let name = str_method(name, py, "strip")?;
            if !name.is_empty() {
                entries.push(name);
            }
        }
    }
    let group_text = str_method(&text_of(&payload.getattr("group")?)?, py, "strip")?;
    let mut names: Strs = Vec::new();
    let mut groups: Strs = if group_text.is_empty() {
        Vec::new()
    } else {
        vec![group_text]
    };
    let group_prefix_length = core::GROUP_PREFIX.chars().count();
    for entry in entries {
        let head: String = entry.chars().take(group_prefix_length).collect();
        if str_method(&head, py, "lower")? == core::GROUP_PREFIX {
            let rest: String = entry.chars().skip(group_prefix_length).collect();
            let rest = str_method(&rest, py, "strip")?;
            if !rest.is_empty() {
                groups.push(rest);
            }
        } else {
            names.push(entry);
        }
    }
    if !names.is_empty() || !groups.is_empty() {
        let pending = if pending.is_truthy()? {
            pending
        } else {
            PyFrozenSet::empty(py)?.into_any()
        };
        return Ok(tool
            .call_method1(
                "_select",
                (
                    call_id,
                    PyList::new(py, names)?,
                    PyList::new(py, groups)?,
                    policy,
                    rc,
                    advertised,
                    given,
                    mark,
                    pending,
                ),
            )?
            .unbind());
    }
    Ok(tool
        .call_method1(
            "_search",
            (call_id, query, policy, rc, advertised, given, mark),
        )?
        .unbind())
}

fn tool_class(py: Python<'_>) -> PyResult<Obj> {
    let body = ClassBody::new(
        py,
        MODULE,
        "ToolSearchTool",
        "Search the admitted catalogue and load the best matches.",
    )?;
    let role = facade_attr(py, "protocore.contracts.tool_roles", "ToolRole")?
        .getattr("discovers_tools")?;
    body.attr("name_", core::TOOL_SEARCH_TOOL_NAME)?
        .attr("tool_roles", PyTuple::new(py, [role])?)?
        .attr("always_load", true)?
        .attr("is_concurrent_safe", false)?
        .attr("is_destructive", false)?
        .attr("description_", DESCRIPTION)?
        .attr("search_hint", SEARCH_HINT)?;
    body.method("__init__", init as MethodBody)?
        .method("_within_allowlist", within_allowlist as MethodBody)?
        .method("_admitted", admitted as MethodBody)?
        .method("_group_members", group_members as MethodBody)?
        .method("_rules", rules as MethodBody)?
        .method("_overflow", overflow as MethodBody)?
        .method("_select", select as MethodBody)?
        .method("_search", search as MethodBody)?;
    body.property("name", tool_name as MethodBody)?
        .property("definition", tool_definition as MethodBody)?;
    let base = facade_attr(py, "protocore.contracts.tools", "Tool")?;
    let class: Bound<'_, PyType> = body.build(&[base])?;
    AsyncMethod::install(
        &class,
        "invoke",
        "self, context, arguments",
        Kind::Coroutine,
        invoke,
    )?;
    py.import("abc")?
        .call_method1("update_abstractmethods", (&class,))?;
    Ok(class.into_any().unbind())
}

const DESCRIPTION: &str = "Find and load tools that are available but not loaded yet. Describe what you need, pass exact names in 'select' (or 'select:' and the names as the query) to load those tools, or pass a group's name in 'group' to load all of its tools. The tools are loaded at once and can be called from your next step; the result says which, and which were already in your tool list. This loads tools only: skills are not tools, and no search here loads one.";
const SEARCH_HINT: &str =
    "find load discover tool capability найти загрузить инструмент возможность";

pub(super) fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Obj>> {
    Ok(match name {
        "ToolSearchTool" => Some(tool_class(py)?),
        _ => None,
    })
}

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    add_function(ns, MODULE, wrap_pyfunction!(_discovers_tools, ns)?)?;
    add_function(ns, MODULE, wrap_pyfunction!(_retrieval_settings, ns)?)?;
    Ok(())
}
