// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Names of the query module that read the run: its history, its
//! configuration, its tool registry. Each is the function the turn reads the
//! same thing with.

use std::collections::HashSet;

use protocore::contracts::llm::{ProviderDelta, ProviderDeltaKind};
use protocore::contracts::tool_chunking::chunkable_content_mutation_names;
use protocore::contracts::types::Message;
use protocore::runtime::llm::delta_bridge::delta_to_turn_events;
use protocore::runtime::query as core;
use protocore::runtime::query::policies::{
    preserve_completed_answer_on_stream_error, tool_call_budget_reached, tool_call_soft_cap,
    tool_calls_left_in_budget,
};
use protocore::runtime::query::stream::{settled_narration_split, tool_call_continues_run};
use protocore::runtime::query::terminal as term;
use protocore::runtime::query_engine::history::this_run_model_turns;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyTuple};

use super::common::{event, host_cx, module, native, raise, tool_call as call_of};
use crate::compat::convert::model_to_host;

/// `_soft_stop_turn_budget(engine, assistant_message_idx)`.
#[pyfunction]
#[pyo3(name = "_soft_stop_turn_budget")]
fn soft_stop_turn_budget(engine: &Bound<'_, PyAny>, assistant_message_idx: i64) -> PyResult<i64> {
    let native = native(engine, "_soft_stop_turn_budget")?;
    Ok(term::wind_down_turn_budget(&native, assistant_message_idx))
}

/// `_provider_call_category(engine)`.
#[pyfunction]
#[pyo3(name = "_provider_call_category")]
fn provider_call_category(engine: &Bound<'_, PyAny>) -> PyResult<&'static str> {
    Ok(core::provider_call_category(&native(
        engine,
        "_provider_call_category",
    )?))
}

/// `_observability_context(engine, *, call_purpose, call_category)`.
#[pyfunction]
#[pyo3(
    name = "_observability_context",
    signature = (engine, *, call_purpose, call_category)
)]
fn observability_context(
    engine: &Bound<'_, PyAny>,
    call_purpose: &str,
    call_category: &str,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_observability_context")?;
    model_to_host(
        engine.py(),
        "protocore.contracts.llm.LLMObservabilityContext",
        &core::observability_context(&native, call_purpose, call_category),
    )
}

/// `_tool_call_budget_reached(engine)`.
#[pyfunction]
#[pyo3(name = "_tool_call_budget_reached")]
fn tool_call_budget_reached_py(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(tool_call_budget_reached(&native(
        engine,
        "_tool_call_budget_reached",
    )?))
}

/// `_tool_call_soft_cap(engine)`.
#[pyfunction]
#[pyo3(name = "_tool_call_soft_cap")]
fn tool_call_soft_cap_py(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(tool_call_soft_cap(&native(engine, "_tool_call_soft_cap")?))
}

/// `_tool_calls_left_in_budget(engine)`.
#[pyfunction]
#[pyo3(name = "_tool_calls_left_in_budget")]
fn tool_calls_left_in_budget_py(engine: &Bound<'_, PyAny>) -> PyResult<Option<i64>> {
    Ok(tool_calls_left_in_budget(&native(
        engine,
        "_tool_calls_left_in_budget",
    )?))
}

/// `_tool_call_continues_run(engine, tool_name)`.
#[pyfunction]
#[pyo3(name = "_tool_call_continues_run")]
fn tool_call_continues_run_py(
    engine: &Bound<'_, PyAny>,
    tool_name: Option<&str>,
) -> PyResult<bool> {
    let native = native(engine, "_tool_call_continues_run")?;
    Ok(tool_call_continues_run(&native, tool_name))
}

/// `_terminal_answer_delivered(engine)`.
#[pyfunction]
#[pyo3(name = "_terminal_answer_delivered")]
fn terminal_answer_delivered(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(term::terminal_answer_delivered(&native(
        engine,
        "_terminal_answer_delivered",
    )?))
}

/// `_terminal_tool_registered(engine)`: through the engine's registry.
#[pyfunction]
#[pyo3(name = "_terminal_tool_registered")]
fn terminal_tool_registered(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = engine.py();
    let native = native(engine, "_terminal_tool_registered")?;
    let cx = host_cx(&native);
    py.detach(|| term::terminal_tool_registered(&native, &cx))
        .map_err(|e| raise(py, e))
}

/// `_trailing_tool_results(engine)`.
#[pyfunction]
#[pyo3(name = "_trailing_tool_results")]
fn trailing_tool_results(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyList>> {
    let py = engine.py();
    let native = native(engine, "_trailing_tool_results")?;
    let blocks = term::trailing_tool_results(&native.history())
        .iter()
        .map(|b| model_to_host(py, "protocore.contracts.types.ToolResultBlock", b))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyList::new(py, blocks)?.unbind())
}

/// `_this_run_model_turns(engine)`: the engine's own message objects, in
/// order, of this run's model turns.
#[pyfunction]
#[pyo3(name = "_this_run_model_turns")]
fn this_run_model_turns_py(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyList>> {
    let py = engine.py();
    let native = native(engine, "_this_run_model_turns")?;
    let history = native.history();
    let picked: HashSet<*const Message> = this_run_model_turns(&history)
        .map(|m| m as *const Message)
        .collect();
    let positions: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| picked.contains(&(*m as *const Message)))
        .map(|(i, _)| i)
        .collect();
    let objects = engine.getattr("history")?;
    let items = positions
        .into_iter()
        .map(|i| objects.get_item(i))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyList::new(py, items)?.unbind())
}

/// `_run_did_non_terminal_work(engine, terminal_tool)`.
#[pyfunction]
#[pyo3(name = "_run_did_non_terminal_work")]
fn run_did_non_terminal_work(engine: &Bound<'_, PyAny>, terminal_tool: &str) -> PyResult<bool> {
    let native = native(engine, "_run_did_non_terminal_work")?;
    Ok(term::run_did_non_terminal_work(
        &native.history(),
        terminal_tool,
    ))
}

/// `_parse_write_call(engine, arguments_json)`: `(path, content_chars)` or
/// `None`.
#[pyfunction]
#[pyo3(name = "_parse_write_call")]
fn parse_write_call(
    engine: &Bound<'_, PyAny>,
    arguments_json: &Bound<'_, PyAny>,
) -> PyResult<Option<(String, usize)>> {
    let native = native(engine, "_parse_write_call")?;
    // `json.loads` of anything but text is a `TypeError`, caught as `None`.
    let Ok(text) = arguments_json.extract::<String>() else {
        return Ok(None);
    };
    Ok(term::parse_write_call(&text, &native.config().tool_roles))
}

/// `_run_written_content_by_path(engine)`: characters written per path.
#[pyfunction]
#[pyo3(name = "_run_written_content_by_path")]
fn run_written_content_by_path(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyDict>> {
    let py = engine.py();
    let native = native(engine, "_run_written_content_by_path")?;
    let config = native.config();
    let written =
        term::run_written_content_by_path(&native.history(), &config.rc, &config.tool_roles);
    let out = PyDict::new(py);
    for (path, chars) in written {
        out.set_item(path, chars)?;
    }
    Ok(out.unbind())
}

/// `_visible_answer_after_work(engine, terminal_tool)`.
#[pyfunction]
#[pyo3(name = "_visible_answer_after_work")]
fn visible_answer_after_work(engine: &Bound<'_, PyAny>, terminal_tool: &str) -> PyResult<String> {
    let native = native(engine, "_visible_answer_after_work")?;
    Ok(term::visible_answer_after_work(
        &native.history(),
        terminal_tool,
    ))
}

/// `_pointer_answer_evidence(engine)`: `(path, answered, written)` or `None`.
#[pyfunction]
#[pyo3(name = "_pointer_answer_evidence")]
fn pointer_answer_evidence(engine: &Bound<'_, PyAny>) -> PyResult<Option<(String, usize, usize)>> {
    let native = native(engine, "_pointer_answer_evidence")?;
    Ok(term::pointer_answer_evidence(
        &native.history(),
        &native.config(),
    ))
}

/// `_pointer_answer_repair_budget_spent(engine)`.
#[pyfunction]
#[pyo3(name = "_pointer_answer_repair_budget_spent")]
fn pointer_answer_repair_budget_spent(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native(engine, "_pointer_answer_repair_budget_spent")?;
    Ok(term::pointer_answer_repair_budget_spent(
        &native.rc(),
        term::prose_gate_latches(&native),
    ))
}

/// `_truncated_call_state_path(engine, tool_call)`.
#[pyfunction]
#[pyo3(name = "_truncated_call_state_path")]
fn truncated_call_state_path(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let native = native(engine, "_truncated_call_state_path")?;
    Ok(term::truncated_call_state_path(
        &native,
        &call_of(tool_call)?,
    ))
}

/// `_truncated_call_path(engine, tool_call)`.
#[pyfunction]
#[pyo3(name = "_truncated_call_path")]
fn truncated_call_path(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<String> {
    let native = native(engine, "_truncated_call_path")?;
    Ok(term::truncated_call_path(&native, &call_of(tool_call)?))
}

/// `_truncated_call_paths(engine, tool_calls)`: each target once, in order.
#[pyfunction]
#[pyo3(name = "_truncated_call_paths")]
fn truncated_call_paths(
    engine: &Bound<'_, PyAny>,
    tool_calls: &Bound<'_, PyAny>,
) -> PyResult<Vec<String>> {
    let native = native(engine, "_truncated_call_paths")?;
    let calls = tool_calls
        .try_iter()?
        .map(|c| call_of(&c?))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(term::truncated_call_paths(&native, &calls))
}

/// `_tool_content_schema(engine, tool_name)`: `(required, chunkable)`.
#[pyfunction]
#[pyo3(name = "_tool_content_schema")]
fn tool_content_schema(
    engine: &Bound<'_, PyAny>,
    tool_name: &str,
) -> PyResult<(Vec<String>, Option<bool>)> {
    let py = engine.py();
    let native = native(engine, "_tool_content_schema")?;
    let cx = host_cx(&native);
    py.detach(|| term::tool_content_schema(&cx, tool_name))
        .map_err(|e| raise(py, e))
}

/// `_salvage_truncated_content(tool_call)`.
#[pyfunction]
#[pyo3(name = "_salvage_truncated_content")]
fn salvage_truncated_content(tool_call: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(term::salvage_truncated_content(&call_of(tool_call)?))
}

/// `_settled_narration_split(engine, text, *, complete)`.
#[pyfunction]
#[pyo3(
    name = "_settled_narration_split",
    signature = (engine, text, *, complete)
)]
fn settled_narration_split_py(
    engine: &Bound<'_, PyAny>,
    text: &str,
    complete: bool,
) -> PyResult<Option<(String, String)>> {
    let native = native(engine, "_settled_narration_split")?;
    Ok(settled_narration_split(&native, text, complete))
}

/// `_run_chunkable_write_names(engine)`: a `frozenset`.
#[pyfunction]
#[pyo3(name = "_run_chunkable_write_names")]
fn run_chunkable_write_names<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyFrozenSet>> {
    let native = native(engine, "_run_chunkable_write_names")?;
    let names = chunkable_content_mutation_names(&native.config().tool_roles);
    PyFrozenSet::new(engine.py(), &names)
}

/// `_rule_project_roots(engine)`: the host's `rule_project_roots`, each as
/// `str`, empty when the engine has none.
#[pyfunction]
#[pyo3(name = "_rule_project_roots")]
fn rule_project_roots<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    let py = engine.py();
    let raw = match engine.getattr("rule_project_roots") {
        Ok(value) => value,
        Err(e) if e.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            return Ok(PyTuple::empty(py));
        }
        Err(e) => return Err(e),
    };
    if !raw.is_truthy()? {
        return Ok(PyTuple::empty(py));
    }
    let items = raw
        .try_iter()?
        .map(|item| item?.str())
        .collect::<PyResult<Vec<_>>>()?;
    PyTuple::new(py, items)
}

/// `_rule_file_tuples(engine)`: the host's `rule_files` as `(str, str)`
/// pairs, empty when the engine has none.
#[pyfunction]
#[pyo3(name = "_rule_file_tuples")]
fn rule_file_tuples<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let py = engine.py();
    let files = match engine.getattr("rule_files") {
        Ok(value) => value,
        Err(e) if e.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            return Ok(PyList::empty(py));
        }
        Err(e) => return Err(e),
    };
    let out = PyList::empty(py);
    if files.is_none() || !files.is_truthy()? {
        return Ok(out);
    }
    for item in files.try_iter()? {
        let item = item?;
        out.append((item.get_item(0)?.str()?, item.get_item(1)?.str()?))?;
    }
    Ok(out)
}

/// `_pin_keep_flag(engine, tool_call)`.
#[pyfunction]
#[pyo3(name = "_pin_keep_flag")]
fn pin_keep_flag(engine: &Bound<'_, PyAny>, tool_call: &Bound<'_, PyAny>) -> PyResult<()> {
    let native = native(engine, "_pin_keep_flag")?;
    core::dispatch::pin_keep_flag(&native, &call_of(tool_call)?);
    Ok(())
}

/// `_record_chunk_write_success(engine, tool_call)`.
#[pyfunction]
#[pyo3(name = "_record_chunk_write_success")]
fn record_chunk_write_success(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let native = native(engine, "_record_chunk_write_success")?;
    core::dispatch::record_chunk_write_success(&native, &call_of(tool_call)?);
    Ok(())
}

/// `_preserve_completed_answer_on_stream_error(engine)`.
#[pyfunction]
#[pyo3(name = "_preserve_completed_answer_on_stream_error")]
fn preserve_completed_answer(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = engine.py();
    let native = native(engine, "_preserve_completed_answer_on_stream_error")?;
    preserve_completed_answer_on_stream_error(&native).map_err(|e| raise(py, e))
}

/// `_resolve_pre_dispatch_terminal_veto(engine, tool_call)`: the host's
/// corrective when it vetoes the call, else `None`.
#[pyfunction]
#[pyo3(name = "_resolve_pre_dispatch_terminal_veto")]
fn resolve_pre_dispatch_terminal_veto(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let py = engine.py();
    let native = native(engine, "_resolve_pre_dispatch_terminal_veto")?;
    let call = call_of(tool_call)?;
    let cx = host_cx(&native);
    py.detach(|| term::resolve_pre_dispatch_terminal_veto(&native, &cx, &call))
        .map_err(|e| raise(py, e.into()))
}

/// `_text_delta_events(engine, text, *, block_idx)`: the held-back text as
/// one delta, through the ordinary mapping; an iterator of the events.
#[pyfunction]
#[pyo3(name = "_text_delta_events", signature = (engine, text, *, block_idx))]
fn text_delta_events<'py>(
    engine: &Bound<'py, PyAny>,
    text: &str,
    block_idx: i64,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    let native = native(engine, "_text_delta_events")?;
    let mut delta = ProviderDelta::new(ProviderDeltaKind::Text);
    delta.content = Some(text.to_owned());
    let events = delta_to_turn_events(
        &delta,
        &native.config().run_id,
        &native.turn_id(),
        block_idx,
    )
    .into_iter()
    .map(|e| event(py, e))
    .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, events)?.try_iter().map(Bound::into_any)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = module(m)?;
    ns.add_function(wrap_pyfunction!(soft_stop_turn_budget, &ns)?)?;
    ns.add_function(wrap_pyfunction!(provider_call_category, &ns)?)?;
    ns.add_function(wrap_pyfunction!(observability_context, &ns)?)?;
    ns.add_function(wrap_pyfunction!(tool_call_budget_reached_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(tool_call_soft_cap_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(tool_calls_left_in_budget_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(tool_call_continues_run_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_answer_delivered, &ns)?)?;
    ns.add_function(wrap_pyfunction!(terminal_tool_registered, &ns)?)?;
    ns.add_function(wrap_pyfunction!(trailing_tool_results, &ns)?)?;
    ns.add_function(wrap_pyfunction!(this_run_model_turns_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_did_non_terminal_work, &ns)?)?;
    ns.add_function(wrap_pyfunction!(parse_write_call, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_written_content_by_path, &ns)?)?;
    ns.add_function(wrap_pyfunction!(visible_answer_after_work, &ns)?)?;
    ns.add_function(wrap_pyfunction!(pointer_answer_evidence, &ns)?)?;
    ns.add_function(wrap_pyfunction!(pointer_answer_repair_budget_spent, &ns)?)?;
    ns.add_function(wrap_pyfunction!(truncated_call_state_path, &ns)?)?;
    ns.add_function(wrap_pyfunction!(truncated_call_path, &ns)?)?;
    ns.add_function(wrap_pyfunction!(truncated_call_paths, &ns)?)?;
    ns.add_function(wrap_pyfunction!(tool_content_schema, &ns)?)?;
    ns.add_function(wrap_pyfunction!(salvage_truncated_content, &ns)?)?;
    ns.add_function(wrap_pyfunction!(settled_narration_split_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_chunkable_write_names, &ns)?)?;
    ns.add_function(wrap_pyfunction!(rule_project_roots, &ns)?)?;
    ns.add_function(wrap_pyfunction!(rule_file_tuples, &ns)?)?;
    ns.add_function(wrap_pyfunction!(pin_keep_flag, &ns)?)?;
    ns.add_function(wrap_pyfunction!(record_chunk_write_success, &ns)?)?;
    ns.add_function(wrap_pyfunction!(preserve_completed_answer, &ns)?)?;
    ns.add_function(wrap_pyfunction!(resolve_pre_dispatch_terminal_veto, &ns)?)?;
    ns.add_function(wrap_pyfunction!(text_delta_events, &ns)?)?;
    Ok(())
}
