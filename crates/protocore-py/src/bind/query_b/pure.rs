// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Names of the query module that read only their arguments.

use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::types::ContentBlock;
use protocore::runtime::query as core;
use protocore::runtime::query::dispatch::{
    is_runtime_internal_metadata_key, safe_finalization_reason_suffix,
};
use protocore::runtime::query::recovery::reason_permits_provider_advance;
use protocore::runtime::query::stream::{split_answer_text_blocks, tool_policy_digest};
use protocore::runtime::query::terminal::{refuses_answer, strip_tool_name_prefix};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule, PyString};

use super::common::{exc as host_exc, module};
use crate::bind::context_manager::common::message_of;
use crate::compat::convert::{model_from_host, model_to_host};

/// `_strip_tool_name_prefix(name)`.
#[pyfunction]
#[pyo3(name = "_strip_tool_name_prefix")]
fn strip_tool_name_prefix_py(name: &str) -> &str {
    strip_tool_name_prefix(name)
}

/// `_refuses_answer(message)`: a gate's corrective turn refusing the answer.
#[pyfunction]
#[pyo3(name = "_refuses_answer")]
fn refuses_answer_py(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(refuses_answer(message_of(message)?.as_ref()))
}

/// `_safe_finalization_reason_suffix(reason)`: only a string is ever echoed.
#[pyfunction]
#[pyo3(name = "_safe_finalization_reason_suffix")]
fn safe_finalization_reason_suffix_py(reason: &Bound<'_, PyAny>) -> PyResult<String> {
    let reason = match reason.cast::<PyString>() {
        Ok(text) => Some(serde_json::Value::String(text.to_str()?.to_owned())),
        Err(_) => None,
    };
    Ok(safe_finalization_reason_suffix(reason.as_ref()))
}

/// `_split_answer_text_blocks(text, narration_prefix_chars)`: the durable
/// text block(s) of a message's prose.
#[pyfunction]
#[pyo3(name = "_split_answer_text_blocks")]
fn split_answer_text_blocks_py(
    py: Python<'_>,
    text: &str,
    narration_prefix_chars: i64,
) -> PyResult<Py<PyList>> {
    // `0 < narration_prefix_chars < len(text)`: a negative cut is no cut.
    let at = usize::try_from(narration_prefix_chars).unwrap_or(0);
    let blocks =
        split_answer_text_blocks(text, at).map_err(|e| super::common::raise(py, e.into()))?;
    let items = blocks
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => {
                model_to_host(py, "protocore.contracts.types.TextBlock", text)
            }
            other => model_to_host(py, "protocore.contracts.types.ContentBlock", other),
        })
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyList::new(py, items)?.unbind())
}

/// `_reason_permits_provider_advance(exc)`.
#[pyfunction]
#[pyo3(name = "_reason_permits_provider_advance")]
fn reason_permits_provider_advance_py(exc: &Bound<'_, PyAny>) -> bool {
    reason_permits_provider_advance(&host_exc(exc))
}

/// `_restored_queue_text(items)`: each item's `text`, stripped.
#[pyfunction]
#[pyo3(name = "_restored_queue_text")]
fn restored_queue_text(items: &Bound<'_, PyAny>) -> PyResult<String> {
    let texts = items
        .try_iter()?
        .map(|item| item?.getattr("text")?.extract::<String>())
        .collect::<PyResult<Vec<_>>>()?;
    Ok(core::resume::restored_queue_text(
        texts.iter().map(String::as_str),
    ))
}

/// `_record_nothing()`: the coordinate's default where there is no partial
/// round to keep.
#[pyfunction]
#[pyo3(name = "_record_nothing")]
fn record_nothing() {}

/// `_turn_budget_after(outcome, max_messages, flags)`.
#[pyfunction]
#[pyo3(name = "_turn_budget_after")]
fn turn_budget_after(
    outcome: &Bound<'_, PyAny>,
    max_messages: i64,
    flags: &Bound<'_, PyAny>,
) -> PyResult<i64> {
    let turn_budget: Option<i64> = outcome.getattr("turn_budget")?.extract()?;
    if let Some(budget) = turn_budget {
        return Ok(budget);
    }
    let extra_turn = outcome.getattr("extra_turn")?.is_truthy()?;
    let at = if extra_turn {
        flags.getattr("assistant_message_idx")?.extract()?
    } else {
        0
    };
    Ok(core::budget_after_restart(
        None,
        extra_turn,
        max_messages,
        at,
    ))
}

/// `_tool_policy_digest(policy)`.
#[pyfunction]
#[pyo3(name = "_tool_policy_digest")]
fn tool_policy_digest_py(policy: &Bound<'_, PyAny>) -> PyResult<String> {
    let policy: ToolVisibilityPolicy = model_from_host(
        policy,
        "protocore.contracts.tool_registry.ToolVisibilityPolicy",
    )?;
    Ok(tool_policy_digest(&policy))
}

/// `_merge_run_metadata_into(metadata, state)`: the run's envelope onto
/// `metadata` in place, the runtime's own names skipped.
#[pyfunction]
#[pyo3(name = "_merge_run_metadata_into")]
fn merge_run_metadata_into(metadata: &Bound<'_, PyAny>, state: &Bound<'_, PyAny>) -> PyResult<()> {
    let envelope = state.getattr("run_metadata")?;
    let items = envelope.call_method0("items")?;
    for item in items.try_iter()? {
        let (key, value): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item?.extract()?;
        let internal = match key.cast::<PyString>() {
            Ok(text) => is_runtime_internal_metadata_key(text.to_str()?),
            Err(_) => false,
        };
        if internal {
            continue;
        }
        metadata.set_item(key, value)?;
    }
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = module(m)?;
    ns.add_function(wrap_pyfunction!(strip_tool_name_prefix_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(refuses_answer_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(safe_finalization_reason_suffix_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(split_answer_text_blocks_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(reason_permits_provider_advance_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(restored_queue_text, &ns)?)?;
    ns.add_function(wrap_pyfunction!(record_nothing, &ns)?)?;
    ns.add_function(wrap_pyfunction!(turn_budget_after, &ns)?)?;
    ns.add_function(wrap_pyfunction!(tool_policy_digest_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(merge_run_metadata_into, &ns)?)?;
    Ok(())
}
