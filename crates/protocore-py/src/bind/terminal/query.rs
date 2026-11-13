// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` about how a turn ends, which
//! the pin's tests call, over `protocore::runtime::query::terminal`.
//!
//! A function of the engine works on the native engine behind the object.
//! One that reaches a port (the tool registry, the prompt provider) is
//! called with a call context of its own, without a drive, so the port is
//! called on this thread, with the GIL released while the crate runs.

use std::collections::HashMap;
use std::sync::Arc;

use protocore::contracts::types::{ContentBlock, ToolResultBlock, ToolUseBlock};
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::{DriveScope, PortError};
use protocore::runtime::query::terminal as core;
use protocore::runtime::query_engine::QueryEngine;
use pyo3::prelude::*;
use pyo3::types::PyModule;

use crate::bind::leaves::facade_attr;
use crate::rt::host_error::port_error_into_py;
use crate::surface::namespace;

use super::common::{model, native_engine, tool_call};

const MODULE: &str = "protocore.runtime.query";

fn host_cx(engine: &QueryEngine) -> CallCx {
    let (scope, _events) = NativeDrive::open();
    let scope: Arc<dyn DriveScope> = scope;
    engine.call_cx(scope, DriveId::next())
}

fn raise(py: Python<'_>, error: PortError) -> PyErr {
    port_error_into_py(py, &error)
}

/// `_resolved_terminal_tool_name(engine)` (`query.py:7733`).
#[pyfunction]
#[pyo3(name = "_resolved_terminal_tool_name")]
fn resolved_terminal_tool_name(engine: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    Ok(core::resolved_terminal_tool_name(&native_engine(engine)?))
}

/// `_history_has_terminal_tool_result(engine)` (`query.py:7752`).
#[pyfunction]
#[pyo3(name = "_history_has_terminal_tool_result")]
fn history_has_terminal_tool_result(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let engine = native_engine(engine)?;
    let expected = engine.config().expected_terminal_tool.clone();
    Ok(core::history_has_terminal_tool_result(
        &engine.history(),
        expected.as_deref(),
    ))
}

/// `_terminal_tool_nudge_required(engine)` (`query.py:7797`).
#[pyfunction]
#[pyo3(name = "_terminal_tool_nudge_required")]
fn terminal_tool_nudge_required(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::terminal_tool_nudge_required(&native_engine(engine)?))
}

/// `_history_has_file_write_result(engine)` (`query.py:7939`).
#[pyfunction]
#[pyo3(name = "_history_has_file_write_result")]
fn history_has_file_write_result(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::history_has_file_write_result(&native_engine(engine)?))
}

/// `_resolved_terminal_tool_nudge_text(engine)` (`query.py:7971`).
#[pyfunction]
#[pyo3(name = "_resolved_terminal_tool_nudge_text")]
fn resolved_terminal_tool_nudge_text(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let cx = host_cx(&native);
    py.detach(|| core::resolved_terminal_tool_nudge_text(&native, &cx))
        .map_err(|e| raise(py, e))
}

/// `_append_terminal_tool_nudge(engine)` (`query.py:9779`).
#[pyfunction]
#[pyo3(name = "_append_terminal_tool_nudge")]
fn append_terminal_tool_nudge(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let cx = host_cx(&native);
    py.detach(|| core::append_terminal_tool_nudge(&native, &cx))
        .map_err(|e| raise(py, e))
}

/// `_terminal_deadline_reached(engine)` (`query.py:8007`), on the engine's
/// clock.
#[pyfunction]
#[pyo3(name = "_terminal_deadline_reached")]
fn terminal_deadline_reached(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    if engine
        .cast::<crate::engine::core::QueryEngineCore>()
        .is_ok()
    {
        return Ok(
            protocore::runtime::query::recovery::terminal_deadline_reached(&native_engine(engine)?),
        );
    }
    // Any other object is read as the pin reads it: `engine.config.rc`,
    // `getattr(engine, "_run_started_monotonic", 0.0)`, `time.monotonic()`.
    let py = engine.py();
    let rc = engine.getattr("config")?.getattr("rc")?;
    let budget: f64 = rc.getattr("agent_max_seconds")?.extract()?;
    if budget <= 0.0 {
        return Ok(false);
    }
    let started: f64 = match engine.getattr("_run_started_monotonic") {
        Ok(value) => value.extract()?,
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => 0.0,
        Err(err) => return Err(err),
    };
    if started == 0.0 {
        return Ok(false);
    }
    let slack: f64 = rc
        .getattr("agent_deadline_finalize_slack_seconds")?
        .extract()?;
    let threshold = (budget - slack).max(0.0);
    let now: f64 = py.import("time")?.call_method0("monotonic")?.extract()?;
    Ok(now - started >= threshold)
}

/// `_is_terminal_tool_name(name, terminal_tool)` (`query.py:8351`): any
/// object; only a `str` can be the tool.
#[pyfunction]
#[pyo3(name = "_is_terminal_tool_name")]
fn is_terminal_tool_name(name: &Bound<'_, PyAny>, terminal_tool: &str) -> PyResult<bool> {
    Ok(match name.cast::<pyo3::types::PyString>() {
        Ok(name) => core::is_terminal_tool_name(name.to_str()?, terminal_tool),
        Err(_) => false,
    })
}

/// `_is_non_terminal_tool_activity(block, terminal_tool, call_names=None)`
/// (`query.py:8363`).
#[pyfunction]
#[pyo3(name = "_is_non_terminal_tool_activity", signature = (block, terminal_tool, call_names=None))]
fn is_non_terminal_tool_activity(
    block: &Bound<'_, PyAny>,
    terminal_tool: &str,
    call_names: Option<HashMap<String, String>>,
) -> PyResult<bool> {
    let py = block.py();
    let types = "protocore.contracts.types";
    let block = if block.is_instance(&facade_attr(py, types, "ToolUseBlock")?)? {
        ContentBlock::ToolUse(model::<ToolUseBlock>(block)?)
    } else if block.is_instance(&facade_attr(py, types, "ToolResultBlock")?)? {
        ContentBlock::ToolResult(model::<ToolResultBlock>(block)?)
    } else {
        return Ok(false);
    };
    let names = call_names.unwrap_or_default();
    let names: HashMap<&str, &str> = names
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    Ok(core::is_non_terminal_tool_activity(
        &block,
        terminal_tool,
        &names,
    ))
}

/// `_has_visible_assistant_prose_after_work(engine, terminal_tool,
/// min_chars)` (`query.py:8422`).
#[pyfunction]
#[pyo3(name = "_has_visible_assistant_prose_after_work")]
fn has_visible_assistant_prose_after_work(
    engine: &Bound<'_, PyAny>,
    terminal_tool: &str,
    min_chars: i64,
) -> PyResult<bool> {
    let engine = native_engine(engine)?;
    Ok(core::prose_after_work(
        &engine.history(),
        terminal_tool,
        min_chars,
    ))
}

/// `_terminal_tool_carries_answer_field(engine, terminal_tool)`
/// (`query.py:8816`).
#[pyfunction]
#[pyo3(name = "_terminal_tool_carries_answer_field")]
fn terminal_tool_carries_answer_field(
    engine: &Bound<'_, PyAny>,
    terminal_tool: &str,
) -> PyResult<bool> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let cx = host_cx(&native);
    py.detach(|| core::terminal_tool_carries_answer_field(&native, &cx, terminal_tool))
        .map_err(|e| raise(py, PortError::from(e)))
}

/// `_prose_gate_just_injected(engine)` (`query.py:8802`).
#[pyfunction]
#[pyo3(name = "_prose_gate_just_injected")]
fn prose_gate_just_injected(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let cx = host_cx(&native);
    let turn = native.turn_state();
    protocore::runtime::turn_policies::sibling_walk::prose_gate_just_injected(&cx, &*turn)
        .map_err(|e| raise(py, e))
}

/// `_terminal_only_enforced(engine)` (`query.py:10404`).
#[pyfunction]
#[pyo3(name = "_terminal_only_enforced")]
fn terminal_only_enforced(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::terminal_only_enforced(&native_engine(engine)?))
}

/// `_terminal_only_blocks(engine, tool_call)` (`query.py:10421`).
#[pyfunction]
#[pyo3(name = "_terminal_only_blocks")]
fn terminal_only_blocks(engine: &Bound<'_, PyAny>, call: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::terminal_only_blocks(
        &native_engine(engine)?,
        &tool_call(call)?,
    ))
}

/// `_terminal_only_error_message(engine, blocked_tool_name)` (`query.py:10457`).
#[pyfunction]
#[pyo3(name = "_terminal_only_error_message")]
fn terminal_only_error_message(
    engine: &Bound<'_, PyAny>,
    blocked_tool_name: &str,
) -> PyResult<String> {
    Ok(core::terminal_only_error_message(
        &native_engine(engine)?,
        blocked_tool_name,
    ))
}

/// `_finalize_prose_gate_applies(engine, tool_call)` (`query.py:8861`).
#[pyfunction]
#[pyo3(name = "_finalize_prose_gate_applies")]
fn finalize_prose_gate_applies(
    engine: &Bound<'_, PyAny>,
    call: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let call = tool_call(call)?;
    let cx = host_cx(&native);
    py.detach(|| core::finalize_prose_gate_applies(&native, &cx, &call))
        .map_err(|e| raise(py, PortError::from(e)))
}

/// `_terminal_candidate_message(tool_call)` (`query.py:8130`).
#[pyfunction]
#[pyo3(name = "_terminal_candidate_message")]
fn terminal_candidate_message(call: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::terminal_candidate_message(&tool_call(call)?))
}

/// `_terminal_candidate_snapshot_args(tool_call)` (`query.py:8148`).
#[pyfunction]
#[pyo3(name = "_terminal_candidate_snapshot_args")]
fn terminal_candidate_snapshot_args(call: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let args = core::terminal_candidate_snapshot_args(&tool_call(call)?);
    crate::types::pydantic::json_to_py(call.py(), &serde_json::Value::Object(args))
}

/// `_terminal_candidate_hash(message)` (`query.py:8163`).
#[pyfunction]
#[pyo3(name = "_terminal_candidate_hash")]
fn terminal_candidate_hash(message: &str) -> String {
    core::terminal_candidate_hash(message)
}

/// `_resolve_terminal_candidate_corrective(engine, tool_call, corrective)`
/// (`query.py:8168`).
#[pyfunction]
#[pyo3(name = "_resolve_terminal_candidate_corrective")]
fn resolve_terminal_candidate_corrective(
    engine: &Bound<'_, PyAny>,
    call: &Bound<'_, PyAny>,
    corrective: Option<String>,
) -> PyResult<Option<String>> {
    Ok(core::resolve_terminal_candidate_corrective(
        &native_engine(engine)?,
        &tool_call(call)?,
        corrective,
    ))
}

/// `_terminal_candidate_repair_applies(engine, tool_call)` (`query.py:8282`).
#[pyfunction]
#[pyo3(name = "_terminal_candidate_repair_applies")]
fn terminal_candidate_repair_applies(
    engine: &Bound<'_, PyAny>,
    call: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    Ok(core::terminal_candidate_repair_applies(
        &native_engine(engine)?,
        &tool_call(call)?,
    ))
}

/// `_count_terminal_answer_cited_refs(tool_call)` (`query.py:9452`).
#[pyfunction]
#[pyo3(name = "_count_terminal_answer_cited_refs")]
fn count_terminal_answer_cited_refs(call: &Bound<'_, PyAny>) -> PyResult<usize> {
    Ok(core::count_terminal_answer_cited_refs(&tool_call(call)?))
}

/// `_pre_dispatch_terminal_verify_applies(engine, tool_call)` (`query.py:9476`).
#[pyfunction]
#[pyo3(name = "_pre_dispatch_terminal_verify_applies")]
fn pre_dispatch_terminal_verify_applies(
    engine: &Bound<'_, PyAny>,
    call: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    Ok(core::pre_dispatch_terminal_verify_applies(
        &native_engine(engine)?,
        &tool_call(call)?,
    ))
}

/// `_apply_terminal_synthesis_output_reserve(engine, max_output_tokens,
/// output_cap)` (`query.py:7879`).
#[pyfunction]
#[pyo3(name = "_apply_terminal_synthesis_output_reserve")]
fn apply_terminal_synthesis_output_reserve(
    engine: &Bound<'_, PyAny>,
    max_output_tokens: i64,
    output_cap: i64,
) -> PyResult<i64> {
    Ok(core::apply_terminal_synthesis_output_reserve(
        &native_engine(engine)?,
        max_output_tokens,
        output_cap,
    ))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns: Bound<'_, PyModule> = namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(resolved_terminal_tool_name, &ns)?)?;
    ns.add_function(wrap_pyfunction!(history_has_terminal_tool_result, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_tool_nudge_required, &ns)?)?;
    ns.add_function(wrap_pyfunction!(history_has_file_write_result, &ns)?)?;
    ns.add_function(wrap_pyfunction!(resolved_terminal_tool_nudge_text, &ns)?)?;
    ns.add_function(wrap_pyfunction!(append_terminal_tool_nudge, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_deadline_reached, &ns)?)?;
    ns.add_function(wrap_pyfunction!(is_terminal_tool_name, &ns)?)?;
    ns.add_function(wrap_pyfunction!(is_non_terminal_tool_activity, &ns)?)?;
    ns.add_function(wrap_pyfunction!(
        has_visible_assistant_prose_after_work,
        &ns
    )?)?;
    ns.add_function(wrap_pyfunction!(terminal_tool_carries_answer_field, &ns)?)?;
    ns.add_function(wrap_pyfunction!(prose_gate_just_injected, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_only_enforced, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_only_blocks, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_only_error_message, &ns)?)?;
    ns.add_function(wrap_pyfunction!(finalize_prose_gate_applies, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_candidate_message, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_candidate_snapshot_args, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_candidate_hash, &ns)?)?;
    ns.add_function(wrap_pyfunction!(
        resolve_terminal_candidate_corrective,
        &ns
    )?)?;
    ns.add_function(wrap_pyfunction!(terminal_candidate_repair_applies, &ns)?)?;
    ns.add_function(wrap_pyfunction!(count_terminal_answer_cited_refs, &ns)?)?;
    ns.add_function(wrap_pyfunction!(pre_dispatch_terminal_verify_applies, &ns)?)?;
    ns.add_function(wrap_pyfunction!(
        apply_terminal_synthesis_output_reserve,
        &ns
    )?)?;
    Ok(())
}
