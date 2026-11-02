// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::HashSet;

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PySet, PyString, PyTuple};

use serde_json::Value;

use protocore::contracts::types::{ToolDefinition, ToolParameterSchema};
use protocore::runtime::tool_preconditions as preconditions;
use protocore::runtime::tool_preconditions::{
    SATISFIED_PRECONDITIONS_KEY, check_preconditions, compute_masked_tools, rebuild_satisfied_set,
    record_satisfaction, resolve_precondition, sorted_satisfied,
};

use crate::compat::{py_to_value, register_submodule};

/// Read one call's arguments off a Python mapping.
///
/// A string stays a string, because only a string argument records a path. Any
/// other value is taken as JSON when it converts, and as an empty object when
/// it does not — a host may put a live object in the bag, and neither the
/// substitution nor the recording has anything to do with one.
pub(crate) fn arguments_from_py(
    obj: Option<&Bound<'_, PyAny>>,
) -> PyResult<IndexMap<String, Value>> {
    let mut out = IndexMap::new();
    let Some(obj) = obj else {
        return Ok(out);
    };
    if obj.is_none() {
        return Ok(out);
    }
    let Ok(dict) = obj.cast::<PyDict>() else {
        return Ok(out);
    };
    for (key, value) in dict.iter() {
        let Ok(name) = key.extract::<String>() else {
            continue;
        };
        if value.is_instance_of::<PyString>() {
            out.insert(name, Value::String(value.extract::<String>()?));
            continue;
        }
        let converted = py_to_value(&value).unwrap_or_else(|_| {
            let _ = value.py();
            Value::Object(serde_json::Map::new())
        });
        out.insert(name, converted);
    }
    Ok(out)
}

/// Read a satisfied set off a collection of entries.
///
/// A string is iterable too, and iterating one would read a stored value as a
/// set of its own characters, so anything that is not a real collection of
/// entries reads as nothing.
pub(crate) fn satisfied_from_py(obj: &Bound<'_, PyAny>) -> HashSet<String> {
    let mut out = HashSet::new();
    if obj.is_instance_of::<PyString>() || obj.is_instance_of::<pyo3::types::PyBytes>() {
        return out;
    }
    let Ok(iterator) = obj.try_iter() else {
        return out;
    };
    for entry in iterator {
        let Ok(entry) = entry else { continue };
        if entry.is_instance_of::<PyString>() {
            if let Ok(text) = entry.extract::<String>() {
                out.insert(text);
            }
        }
    }
    out
}

/// Read a satisfied set out of the one cell the helper bag keeps it in.
///
/// Only the three shapes the set is ever stored as are read back — a set, a
/// list or a tuple. Anything else in that cell is something a host put there,
/// and reading it as a satisfied set would admit entries nothing recorded.
pub(crate) fn stored_satisfied_from_py(obj: &Bound<'_, PyAny>) -> HashSet<String> {
    let known = obj.is_instance_of::<PySet>()
        || obj.is_instance_of::<PyList>()
        || obj.is_instance_of::<PyTuple>();
    if !known {
        return HashSet::new();
    }
    satisfied_from_py(obj)
}

fn satisfied_to_py(py: Python<'_>, satisfied: &HashSet<String>) -> PyResult<Py<PyAny>> {
    Ok(PySet::new(py, sorted_satisfied(satisfied))?
        .unbind()
        .into_any())
}

/// A list of strings off a Python sequence, or nothing.
fn string_list(obj: Option<&Bound<'_, PyAny>>) -> Option<Vec<String>> {
    let obj = obj?;
    if obj.is_none() {
        return None;
    }
    let mut out = Vec::new();
    for entry in obj.try_iter().ok()? {
        let Ok(entry) = entry else { continue };
        if let Ok(text) = entry.extract::<String>() {
            out.push(text);
        }
    }
    Some(out)
}

#[pyfunction]
#[pyo3(name = "resolve_precondition", signature = (pattern, arguments))]
fn py_resolve_precondition(pattern: &str, arguments: Option<Bound<'_, PyAny>>) -> PyResult<String> {
    let arguments = arguments_from_py(arguments.as_ref())?;
    Ok(resolve_precondition(pattern, &arguments))
}

#[pyfunction]
#[pyo3(name = "check_preconditions", signature = (*, preconditions, arguments, satisfied))]
fn py_check_preconditions(
    preconditions: Bound<'_, PyAny>,
    arguments: Option<Bound<'_, PyAny>>,
    satisfied: Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let patterns = string_list(Some(&preconditions)).unwrap_or_default();
    let arguments = arguments_from_py(arguments.as_ref())?;
    let satisfied = satisfied_from_py(&satisfied);
    Ok(check_preconditions(&patterns, &arguments, &satisfied))
}

#[pyfunction]
#[pyo3(name = "record_satisfaction", signature = (*, tool_name, arguments, satisfied, path_fields=None))]
fn py_record_satisfaction(
    tool_name: &str,
    arguments: Option<Bound<'_, PyAny>>,
    satisfied: Bound<'_, PyAny>,
    path_fields: Option<Bound<'_, PyAny>>,
) -> PyResult<()> {
    let arguments = arguments_from_py(arguments.as_ref())?;
    let before = satisfied_from_py(&satisfied);
    let mut entries = before.clone();
    let fields = string_list(path_fields.as_ref());
    record_satisfaction(tool_name, &arguments, &mut entries, fields.as_deref());
    // The caller owns the set and expects the new entries in it. A container
    // that cannot take them says so, the way it would if it were being added to
    // directly.
    for entry in sorted_satisfied(&entries) {
        if !before.contains(&entry) {
            satisfied.call_method1("add", (entry,))?;
        }
    }
    Ok(())
}

#[pyfunction]
#[pyo3(name = "compute_masked_tools", signature = (*, tool_definitions, satisfied))]
fn py_compute_masked_tools(
    py: Python<'_>,
    tool_definitions: Bound<'_, PyAny>,
    satisfied: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let entries = satisfied_from_py(&satisfied);
    let mut definitions: Vec<ToolDefinition> = Vec::new();
    for tool in tool_definitions.try_iter()? {
        let tool = tool?;
        let preconditions = tool
            .getattr("preconditions")
            .ok()
            .and_then(|value| string_list(Some(&value)));
        let name = tool
            .getattr("name")
            .ok()
            .and_then(|value| value.extract::<String>().ok())
            .unwrap_or_default();
        definitions.push(ToolDefinition {
            name,
            description: String::new(),
            parameters: ToolParameterSchema {
                r#type: "object".to_string(),
                properties: IndexMap::new(),
                required: Vec::new(),
                additional_properties: None,
                chunkable_content_mutation: None,
            },
            preconditions,
            path_fields: None,
        });
    }
    let masked = compute_masked_tools(&definitions, &entries);
    let out = PyDict::new(py);
    for (name, reason) in masked {
        out.set_item(name, reason)?;
    }
    Ok(out.into_any().unbind())
}

#[pyfunction]
#[pyo3(name = "load_satisfied_set", signature = (helpers, *, history=None))]
fn py_load_satisfied_set(
    py: Python<'_>,
    helpers: Option<Bound<'_, PyAny>>,
    history: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let mut stored: HashSet<String> = HashSet::new();
    if let Some(helpers) = helpers.as_ref() {
        if !helpers.is_none() {
            if let Ok(dict) = helpers.cast::<PyDict>() {
                if let Some(raw) = dict.get_item(SATISFIED_PRECONDITIONS_KEY)? {
                    stored = stored_satisfied_from_py(&raw);
                }
            }
        }
    }
    if !stored.is_empty() {
        return satisfied_to_py(py, &stored);
    }
    let Some(history) = history else {
        return satisfied_to_py(py, &HashSet::new());
    };
    if history.is_none() {
        return satisfied_to_py(py, &HashSet::new());
    }
    let mut replay: Vec<(String, IndexMap<String, Value>)> = Vec::new();
    for entry in history.try_iter()? {
        // Each entry is a pair; a caller replaying a transcript may hold it as
        // a tuple or as a list, and the reference unpacks either.
        let entry = entry?;
        let tool_name: String = entry.get_item(0)?.extract()?;
        let arguments = arguments_from_py(Some(&entry.get_item(1)?))?;
        replay.push((tool_name, arguments));
    }
    satisfied_to_py(py, &rebuild_satisfied_set(&replay))
}

#[pyfunction]
#[pyo3(name = "store_satisfied_set", signature = (helpers, satisfied))]
fn py_store_satisfied_set(
    helpers: Option<Bound<'_, PyAny>>,
    satisfied: Bound<'_, PyAny>,
) -> PyResult<()> {
    let Some(helpers) = helpers else {
        return Ok(());
    };
    if helpers.is_none() {
        return Ok(());
    }
    let entries = satisfied_from_py(&satisfied);
    let stored = PyList::new(helpers.py(), sorted_satisfied(&entries))?;
    helpers.set_item(SATISFIED_PRECONDITIONS_KEY, stored)
}

#[pyfunction]
#[pyo3(name = "derive_satisfied_from_messages", signature = (messages))]
fn py_derive_satisfied_from_messages(
    py: Python<'_>,
    messages: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let types = py.import("protocore.contracts.types")?;
    let tool_use_block = types.getattr("ToolUseBlock")?;
    let mut replay: Vec<(String, IndexMap<String, Value>)> = Vec::new();
    for message in messages.try_iter()? {
        let message = message?;
        let role = message
            .getattr("role")
            .ok()
            .and_then(|value| value.extract::<String>().ok())
            .unwrap_or_default();
        if role != "assistant" {
            continue;
        }
        let Ok(blocks) = message.getattr("content_blocks") else {
            continue;
        };
        if blocks.is_none() {
            continue;
        }
        for block in blocks.try_iter()? {
            let block = block?;
            if !block.is_instance(&tool_use_block)? {
                continue;
            }
            let kind = block
                .getattr("kind")
                .ok()
                .and_then(|value| value.extract::<String>().ok())
                .unwrap_or_default();
            if kind != "tool_use" {
                continue;
            }
            let mut arguments: IndexMap<String, Value> = IndexMap::new();
            if let Ok(raw) = block.getattr("arguments_json") {
                if let Ok(text) = raw.extract::<String>() {
                    if !text.is_empty() {
                        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) {
                            arguments = map.into_iter().collect();
                        }
                    }
                }
            }
            let name = block
                .getattr("name")?
                .extract::<String>()
                .unwrap_or_default();
            replay.push((name, arguments));
        }
    }
    satisfied_to_py(py, &rebuild_satisfied_set(&replay))
}

/// Collapse a workspace-relative path the way a comparison needs it.
#[pyfunction]
#[pyo3(name = "_normalize_path")]
fn py_normalize_path(value: &str) -> String {
    preconditions::normalize_path(value)
}

/// Whether a resolved precondition is already satisfied.
#[pyfunction]
#[pyo3(name = "_is_precondition_satisfied", signature = (*, resolved, satisfied))]
fn py_is_precondition_satisfied(
    resolved: &str,
    satisfied: std::collections::HashSet<String>,
) -> bool {
    preconditions::is_precondition_satisfied(resolved, &satisfied)
}

/// The path fields whose writes prove a later precondition.
#[pyfunction]
#[pyo3(name = "_satisfaction_path_fields", signature = (*, tool_name, path_fields))]
fn py_satisfaction_path_fields(tool_name: &str, path_fields: Option<Vec<String>>) -> Vec<String> {
    preconditions::satisfaction_path_fields(tool_name, path_fields.as_deref())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "tool_preconditions",
        "protocore._native.runtime.tool_preconditions",
    )?;
    m.add("SATISFIED_PRECONDITIONS_KEY", SATISFIED_PRECONDITIONS_KEY)?;
    m.add_function(wrap_pyfunction!(py_resolve_precondition, &m)?)?;
    m.add_function(wrap_pyfunction!(py_check_preconditions, &m)?)?;
    m.add_function(wrap_pyfunction!(py_record_satisfaction, &m)?)?;
    m.add_function(wrap_pyfunction!(py_compute_masked_tools, &m)?)?;
    m.add_function(wrap_pyfunction!(py_load_satisfied_set, &m)?)?;
    m.add_function(wrap_pyfunction!(py_store_satisfied_set, &m)?)?;
    m.add_function(wrap_pyfunction!(py_derive_satisfied_from_messages, &m)?)?;
    m.add_function(wrap_pyfunction!(py_normalize_path, &m)?)?;
    m.add_function(wrap_pyfunction!(py_is_precondition_satisfied, &m)?)?;
    m.add_function(wrap_pyfunction!(py_satisfaction_path_fields, &m)?)?;
    m.add("PARAM_PATTERN", preconditions::PARAM_PATTERN)?;
    m.add(
        "_DEFAULT_PATH_FIELDS",
        preconditions::DEFAULT_PATH_FIELDS.to_vec(),
    )?;
    let by_suffix: Vec<(&str, Bound<'_, PyTuple>)> = preconditions::PATH_FIELDS_BY_TOOL_SUFFIX
        .iter()
        .map(|(suffix, fields)| Ok((*suffix, PyTuple::new(m.py(), *fields)?)))
        .collect::<PyResult<_>>()?;
    m.add("_PRECONDITION_PATH_FIELDS_BY_TOOL_SUFFIX", by_suffix)?;
    Ok(())
}
