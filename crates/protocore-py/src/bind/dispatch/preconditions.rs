// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_preconditions`: the per-tool dependency graph.
//!
//! The resolution of a pattern, the check, the satisfaction entries a call
//! records, the masking and the replay of a transcript are the crate's
//! (`protocore::runtime::tool_preconditions`). The binding reads a call's
//! arguments as the reference reads them (`arguments.get(key)`, `str()` of
//! the value, `isinstance(value, str)`), and adds what the crate records to
//! the caller's own `set`.

use std::collections::HashSet;

use protocore::runtime::tool_preconditions::{self as core, PreconditionArguments};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySet, PyString, PyTuple};

use super::common::{TYPES, facade_once};
use crate::bind::leaves::{add_function, publish_lazy};

const MODULE: &str = "protocore.runtime.tool_preconditions";

/// A call's arguments read off the host's mapping, every `str` key with
/// `str(value)` (none for `None`) and the value itself when it is a `str`.
struct HostArguments {
    values: Vec<(String, Option<String>, Option<String>)>,
}

impl HostArguments {
    fn read(arguments: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut values = Vec::new();
        let items = arguments.call_method0("items")?;
        for item in items.try_iter()? {
            let item = item?;
            let (key, value): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item.extract()?;
            let Ok(key) = key.cast::<PyString>() else {
                continue;
            };
            let key = key.to_str()?.to_owned();
            // `arguments.get(key)` answers the value the mapping holds.
            let text = if value.is_none() {
                None
            } else {
                Some(value.str()?.to_str()?.to_owned())
            };
            let string = match value.cast::<PyString>() {
                Ok(s) => Some(s.to_str()?.to_owned()),
                Err(_) => None,
            };
            values.push((key, text, string));
        }
        Ok(Self { values })
    }

    fn find(&self, key: &str) -> Option<&(String, Option<String>, Option<String>)> {
        self.values.iter().find(|(k, _, _)| k == key)
    }
}

impl PreconditionArguments for HostArguments {
    fn text(&self, key: &str) -> Option<String> {
        self.find(key).and_then(|(_, text, _)| text.clone())
    }

    fn string(&self, key: &str) -> Option<String> {
        self.find(key).and_then(|(_, _, string)| string.clone())
    }
}

fn strings(items: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    items.try_iter()?.map(|item| item?.extract()).collect()
}

fn string_set(items: &Bound<'_, PyAny>) -> PyResult<HashSet<String>> {
    items.try_iter()?.map(|item| item?.extract()).collect()
}

/// Normalize a workspace-relative path for consistent comparison.
#[pyfunction]
#[pyo3(name = "_normalize_path")]
fn normalize_path(value: &str) -> String {
    core::normalize_path(value)
}

/// Substitute ``{param}`` placeholders in *pattern* with *arguments* values.
#[pyfunction]
fn resolve_precondition(pattern: &str, arguments: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::resolve_precondition(
        pattern,
        &HostArguments::read(arguments)?,
    ))
}

/// Check if all *preconditions* are satisfied.
#[pyfunction]
#[pyo3(signature = (*, preconditions, arguments, satisfied))]
fn check_preconditions(
    preconditions: &Bound<'_, PyAny>,
    arguments: &Bound<'_, PyAny>,
    satisfied: &Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    Ok(core::check_preconditions(
        &strings(preconditions)?,
        &HostArguments::read(arguments)?,
        &string_set(satisfied)?,
    ))
}

#[pyfunction]
#[pyo3(name = "_is_precondition_satisfied", signature = (*, resolved, satisfied))]
fn is_precondition_satisfied(resolved: &str, satisfied: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::is_precondition_satisfied(
        resolved,
        &string_set(satisfied)?,
    ))
}

#[pyfunction]
#[pyo3(name = "_satisfaction_path_fields", signature = (*, tool_name, path_fields))]
fn satisfaction_path_fields(
    tool_name: &str,
    path_fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<String>> {
    let fields = match path_fields {
        Some(fields) if !fields.is_none() => Some(strings(fields)?),
        _ => None,
    };
    Ok(core::satisfaction_path_fields(tool_name, fields.as_deref()))
}

/// Record that *tool_name* was successfully called, satisfying future preconditions.
#[pyfunction]
#[pyo3(signature = (*, tool_name, arguments, satisfied, path_fields=None))]
fn record_satisfaction(
    tool_name: &str,
    arguments: &Bound<'_, PyAny>,
    satisfied: &Bound<'_, PyAny>,
    path_fields: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let fields = match path_fields {
        Some(fields) if !fields.is_none() => Some(strings(fields)?),
        _ => None,
    };
    let mut added = HashSet::new();
    core::record_satisfaction(
        tool_name,
        &HostArguments::read(arguments)?,
        &mut added,
        fields.as_deref(),
    );
    // The bare name first, as the reference adds it.
    satisfied.call_method1("add", (tool_name,))?;
    for entry in added {
        if entry != tool_name {
            satisfied.call_method1("add", (entry,))?;
        }
    }
    Ok(())
}

/// Return ``{tool_name: denial_reason}`` for tools with unmet bare-name preconditions.
#[pyfunction]
#[pyo3(signature = (*, tool_definitions, satisfied))]
fn compute_masked_tools<'py>(
    py: Python<'py>,
    tool_definitions: &Bound<'py, PyAny>,
    satisfied: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let mut tools: Vec<(String, Vec<String>)> = Vec::new();
    for tool in tool_definitions.try_iter()? {
        let tool = tool?;
        // `getattr(tool, "preconditions", None) or []`
        let preconditions = match tool.getattr_opt("preconditions")? {
            Some(p) if p.is_truthy()? => strings(&p)?,
            _ => Vec::new(),
        };
        if preconditions.is_empty() {
            continue;
        }
        // `getattr(tool, "name", "")`, read only for a tool that has some.
        let name: String = match tool.getattr_opt("name")? {
            Some(name) => name.extract()?,
            None => String::new(),
        };
        tools.push((name, preconditions));
    }
    let masked = core::compute_masked_tools(
        tools.iter().map(|(n, p)| (n.as_str(), p.as_slice())),
        &string_set(satisfied)?,
    );
    let out = PyDict::new(py);
    for (name, denial) in masked {
        out.set_item(name, denial)?;
    }
    Ok(out)
}

/// Rebuild the satisfied set by replaying every tool_use in *messages*.
///
/// Each message is read as the reference reads it: `getattr(message,
/// "role", None) is MessageRole.assistant`, every block an instance of
/// `ToolUseBlock` whose `kind is ContentBlockKind.tool_use`, its
/// `arguments_json` when a non-empty `str`.
#[pyfunction]
fn derive_satisfied_from_messages<'py>(
    py: Python<'py>,
    messages: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PySet>> {
    let assistant = facade_once!(py, TYPES, "MessageRole", "assistant")?;
    let tool_use_kind = facade_once!(py, TYPES, "ContentBlockKind", "tool_use")?;
    let use_class = facade_once!(py, TYPES, "ToolUseBlock")?;
    let mut rebuilt = HashSet::new();
    for message in messages.try_iter()? {
        let message = message?;
        match message.getattr_opt("role")? {
            Some(role) if role.is(&assistant) => {}
            _ => continue,
        }
        let blocks = match message.getattr_opt("content_blocks")? {
            Some(blocks) if blocks.is_truthy()? => blocks,
            _ => continue,
        };
        for block in blocks.try_iter()? {
            let block = block?;
            if !block.is_instance(&use_class)? {
                continue;
            }
            match block.getattr_opt("kind")? {
                Some(kind) if kind.is(&tool_use_kind) => {}
                _ => continue,
            }
            let raw = block.getattr_opt("arguments_json")?;
            let arguments = match raw.as_ref().and_then(|r| r.cast::<PyString>().ok()) {
                Some(raw) => core::decode_arguments(raw.to_str()?),
                None => serde_json::Map::new(),
            };
            let name: String = block.getattr("name")?.extract()?;
            core::record_satisfaction(&name, &arguments, &mut rebuilt, None);
        }
    }
    PySet::new(py, rebuilt)
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "logger" => Some(
            py.import("logging")?
                .call_method1("getLogger", (MODULE,))?
                .unbind(),
        ),
        "_PARAM_RE" => Some(
            py.import("re")?
                .call_method1("compile", (r"\{(\w+)\}",))?
                .unbind(),
        ),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add(
        "_DEFAULT_PATH_FIELDS",
        PyList::new(py, core::DEFAULT_PATH_FIELDS)?,
    )?;
    let by_suffix = PyDict::new(py);
    for (suffix, fields) in core::PATH_FIELDS_BY_TOOL_SUFFIX {
        by_suffix.set_item(suffix, PyTuple::new(py, fields)?)?;
    }
    ns.add("_PRECONDITION_PATH_FIELDS_BY_TOOL_SUFFIX", by_suffix)?;
    add_function(&ns, MODULE, wrap_pyfunction!(normalize_path, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(resolve_precondition, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(check_preconditions, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(is_precondition_satisfied, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(satisfaction_path_fields, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(record_satisfaction, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(compute_masked_tools, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(derive_satisfied_from_messages, &ns)?,
    )?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
