// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::HashSet;

use pyo3::prelude::*;
use pyo3::types::{PyFrozenSet, PyList, PyModule};

use protocore::runtime::result_eviction::{self, EVICTABLE_TOOLS};

use crate::compat::register_submodule;
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::types::{message_from_py, message_to_py};
use crate::runtime::context::compaction::messages_from_py;

/// Whether this content is already a compaction placeholder.
#[pyfunction]
#[pyo3(name = "is_compacted_placeholder")]
fn is_compacted_placeholder_py(content: &str) -> bool {
    result_eviction::is_compacted_placeholder(content)
}

/// The tool whose call produced the result carrying `tool_call_id`.
#[pyfunction]
#[pyo3(name = "tool_name_for_result")]
fn tool_name_for_result_py(
    history: Bound<'_, PyAny>,
    tool_call_id: &str,
) -> PyResult<Option<String>> {
    let history = messages_from_py(&history)?;
    Ok(result_eviction::tool_name_for_result(
        &history,
        tool_call_id,
    ))
}

/// Whether this result is marked to survive eviction.
#[pyfunction]
#[pyo3(name = "is_pinned_result")]
#[pyo3(signature = (block, pinned_ids, *, keep_marked))]
fn is_pinned_result_py(
    block: Bound<'_, PyAny>,
    pinned_ids: Bound<'_, PyAny>,
    keep_marked: bool,
) -> PyResult<bool> {
    let tool_call_id: String = block.getattr("tool_call_id")?.extract()?;
    let metadata = crate::compat::py_to_value(&block.getattr("metadata")?)?;
    let metadata = match metadata {
        serde_json::Value::Object(map) => map.into_iter().collect(),
        _ => indexmap::IndexMap::new(),
    };
    let mut pinned: HashSet<String> = HashSet::new();
    for item in pinned_ids.try_iter()? {
        pinned.insert(item?.extract::<String>()?);
    }
    Ok(result_eviction::is_pinned_result(
        &tool_call_id,
        &metadata,
        &pinned,
        keep_marked,
    ))
}

/// Rewrite the history the provider will see, and name what was replaced.
#[pyfunction]
#[pyo3(name = "evict_history_for_llm")]
#[pyo3(signature = (history, rc, pinned_ids=None))]
fn evict_history_for_llm_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
    rc: Bound<'_, PyAny>,
    pinned_ids: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let originals: Vec<Py<PyAny>> = history
        .try_iter()?
        .map(|item| item.map(Bound::unbind))
        .collect::<PyResult<Vec<_>>>()?;
    let read: Vec<protocore::contracts::types::Message> = originals
        .iter()
        .map(|item| message_from_py(item.bind(py)))
        .collect::<PyResult<Vec<_>>>()?;
    let constants = snapshot_from_py(&rc)?;
    let mut pinned: HashSet<String> = HashSet::new();
    if let Some(ids) = pinned_ids {
        for item in ids.try_iter()? {
            pinned.insert(item?.extract::<String>()?);
        }
    }
    let (rewritten, evicted) = result_eviction::evict_history_for_llm(&read, &constants, &pinned);
    // A message the pass left alone is handed back as the caller's own object,
    // so a host that identity-compares an untouched turn still recognises it.
    let out = PyList::empty(py);
    for (index, message) in rewritten.into_iter().enumerate() {
        if message == read[index] {
            out.append(originals[index].bind(py))?;
        } else {
            out.append(message_to_py(py, message)?)?;
        }
    }
    let ids = PyList::new(py, evicted)?;
    Ok((out, ids).into_pyobject(py)?.unbind().into_any())
}

/// Cap the number of lines a tool result contributes.
#[pyfunction]
#[pyo3(name = "apply_line_cap")]
fn apply_line_cap_py(content: &str, max_lines: i64) -> String {
    result_eviction::apply_line_cap(content, max_lines)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "result_eviction",
        "protocore._native.runtime.result_eviction",
    )?;
    m.add(
        "EVICTABLE_TOOLS",
        PyFrozenSet::new(m.py(), EVICTABLE_TOOLS)?,
    )?;
    m.add_function(wrap_pyfunction!(is_compacted_placeholder_py, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_name_for_result_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_pinned_result_py, &m)?)?;
    m.add_function(wrap_pyfunction!(evict_history_for_llm_py, &m)?)?;
    m.add_function(wrap_pyfunction!(apply_line_cap_py, &m)?)?;
    Ok(())
}
