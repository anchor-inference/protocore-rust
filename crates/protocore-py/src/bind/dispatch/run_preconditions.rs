// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.run_tool_preconditions`: the tools a run must call
//! before it may answer.
//!
//! The progress rules are the crate's
//! (`protocore::runtime::run_tool_preconditions`). The functions take any
//! engine, as the reference does: the entries are read off
//! `engine.config.tool_preconditions` and the counters off the engine's
//! four private attributes, which on the native engine are slots over the
//! crate's [`RunPreconditionState`] (registered here), so what a function
//! writes is what the native turn reads. Only the counters a rule changed
//! are written back.

use protocore::contracts::types::{Message, ToolPrecondition};
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::run_tool_preconditions::{self as core, RunPreconditionState};
use pyo3::IntoPyObjectExt;
use pyo3::prelude::*;

use crate::compat::convert::model_from_host;
use crate::engine::core::QueryEngineCore;
use crate::engine::slot_attrs::{SlotAttr, register as register_slot};
use crate::types::contracts::types::shared_message;

const MODULE: &str = "protocore.runtime.run_tool_preconditions";
const AREA: &str = "dispatch";

const INDEX: &str = "_tool_precondition_index";
const CALLS: &str = "_tool_precondition_calls";
const ATTEMPTS: &str = "_tool_precondition_attempts";
const LAST_ERROR: &str = "_tool_precondition_last_error";

// --- the engine's attributes ---------------------------------------------------

/// The entries of `engine.config.tool_preconditions`: the objects, and the
/// crate's reading of them.
fn entries<'py>(
    engine: &Bound<'py, PyAny>,
) -> PyResult<(Vec<Bound<'py, PyAny>>, Vec<ToolPrecondition>)> {
    let objects: Vec<Bound<'py, PyAny>> = engine
        .getattr("config")?
        .getattr("tool_preconditions")?
        .try_iter()?
        .collect::<PyResult<_>>()?;
    let read = objects
        .iter()
        .map(|entry| -> PyResult<ToolPrecondition> {
            Ok(ToolPrecondition {
                tool: entry.getattr("tool")?.extract()?,
                calls: entry.getattr("calls")?.extract()?,
            })
        })
        .collect::<PyResult<_>>()?;
    Ok((objects, read))
}

fn read_state(engine: &Bound<'_, PyAny>) -> PyResult<RunPreconditionState> {
    let last_error = engine.getattr(LAST_ERROR)?;
    Ok(RunPreconditionState {
        index: engine.getattr(INDEX)?.extract()?,
        calls: engine.getattr(CALLS)?.extract()?,
        attempts: engine.getattr(ATTEMPTS)?.extract()?,
        last_error: if last_error.is_none() {
            None
        } else {
            Some(last_error.extract()?)
        },
    })
}

/// Write back the counters `after` changed, in the reference's order.
fn write_state(
    engine: &Bound<'_, PyAny>,
    before: &RunPreconditionState,
    after: &RunPreconditionState,
) -> PyResult<()> {
    if after.calls != before.calls {
        engine.setattr(CALLS, after.calls)?;
    }
    if after.attempts != before.attempts {
        engine.setattr(ATTEMPTS, after.attempts)?;
    }
    if after.last_error != before.last_error {
        engine.setattr(LAST_ERROR, after.last_error.as_deref())?;
    }
    if after.index != before.index {
        engine.setattr(INDEX, after.index)?;
    }
    Ok(())
}

fn rc_int(engine: &Bound<'_, PyAny>, name: &str) -> PyResult<i64> {
    engine
        .getattr("config")?
        .getattr("rc")?
        .getattr(name)?
        .extract()
}

/// The `IndexError` of `entries[index]` with an index before the start.
fn index_error(error: core::IndexOutOfRange) -> PyErr {
    pyo3::exceptions::PyIndexError::new_err(error.to_string())
}

// --- the functions ---------------------------------------------------------------

/// Return the outstanding precondition entry, or ``None`` when there is none.
#[pyfunction]
fn current_entry<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let (objects, read) = entries(engine)?;
    let state = RunPreconditionState {
        index: engine.getattr(INDEX)?.extract()?,
        ..Default::default()
    };
    let at = core::entry_position(&read, &state).map_err(index_error)?;
    Ok(at.and_then(|at| objects.get(at).cloned()))
}

/// Return the tool name to force on this turn, or ``None`` to force nothing.
#[pyfunction]
fn outstanding_tool<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    match current_entry(engine)? {
        Some(entry) => Ok(Some(entry.getattr("tool")?)),
        None => Ok(None),
    }
}

/// Spend one attempt on the current entry.
#[pyfunction]
#[pyo3(signature = (engine, *, error=None))]
fn charge_attempt(engine: &Bound<'_, PyAny>, error: Option<&str>) -> PyResult<()> {
    let (_, read) = entries(engine)?;
    let before = read_state(engine)?;
    let mut after = before.clone();
    let limit = rc_int(engine, "run_tool_precondition_error_max_chars")?;
    core::charge_attempt_of(&read, &mut after, error, limit).map_err(index_error)?;
    write_state(engine, &before, &after)
}

/// Fold one tool result into precondition progress.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, content, *, is_error))]
fn observe_tool_result(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    content: &str,
    is_error: bool,
) -> PyResult<()> {
    let name: String = tool_call.getattr("name")?.extract()?;
    observe(engine, &name, content, is_error)
}

fn observe(engine: &Bound<'_, PyAny>, name: &str, content: &str, is_error: bool) -> PyResult<()> {
    let (_, read) = entries(engine)?;
    let before = read_state(engine)?;
    let mut after = before.clone();
    let limit = rc_int(engine, "run_tool_precondition_error_max_chars")?;
    core::observe_tool_result_of(&read, &mut after, name, content, is_error, limit)
        .map_err(index_error)?;
    write_state(engine, &before, &after)
}

fn message_of(message: &Bound<'_, PyAny>) -> PyResult<std::sync::Arc<Message>> {
    match shared_message(message) {
        Some(native) => Ok(native),
        None => Ok(std::sync::Arc::new(model_from_host::<Message>(
            message,
            "protocore.contracts.types.Message",
        )?)),
    }
}

/// Fold a tool-result message a CALLER injected into precondition progress.
#[pyfunction]
fn observe_injected_result_message(
    engine: &Bound<'_, PyAny>,
    message: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let message = message_of(message)?;
    for (tool_call_id, content, is_error) in core::injected_results(&message) {
        let name = tool_name_in_history(engine, tool_call_id)?;
        if name.is_empty() {
            continue;
        }
        observe(engine, &name, content, is_error)?;
    }
    Ok(())
}

/// The name of the call ``tool_call_id`` names, as the transcript records it.
#[pyfunction]
#[pyo3(name = "_tool_name_in_history")]
fn tool_name_in_history(engine: &Bound<'_, PyAny>, tool_call_id: &str) -> PyResult<String> {
    if let Ok(native) = engine.cast::<QueryEngineCore>() {
        let engine = native.get().engine("_tool_name_in_history")?;
        return Ok(core::tool_name_in_history(&engine.history(), tool_call_id));
    }
    // A host's engine: the transcript `_this_run_messages(engine)` gives.
    let py = engine.py();
    let messages =
        crate::bind::leaves::facade_attr(py, "protocore.runtime.query", "_this_run_messages")?
            .call1((engine,))?;
    let held: Vec<Message> = messages
        .try_iter()?
        .map(|m| message_of(&m?).map(|m| (*m).clone()))
        .collect::<PyResult<_>>()?;
    let snapshot: protocore::ports::engine_view::HistorySnapshot = held.into();
    // Already this run's messages: walk them all.
    Ok(core::tool_name_in_messages(snapshot.iter(), tool_call_id))
}

/// True when the current entry has burnt its whole attempt budget.
#[pyfunction]
fn is_exhausted(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let (_, read) = entries(engine)?;
    let state = read_state(engine)?;
    if core::entry_position(&read, &state)
        .map_err(index_error)?
        .is_none()
    {
        return Ok(false);
    }
    let max = rc_int(engine, "run_tool_precondition_max_attempts")?;
    core::is_exhausted_of(&read, &state, max).map_err(index_error)
}

/// Reason for an exhausted entry, naming the tool and its last error.
#[pyfunction]
fn failure_message(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    let (_, read) = entries(engine)?;
    let state = read_state(engine)?;
    core::failure_message_of(&read, &state, &protocore::prompts::value::str_repr)
        .map_err(index_error)
}

/// Clip error text to the RC bound before it is retained on the engine.
#[pyfunction]
#[pyo3(name = "_clip_error")]
fn clip_error(engine: &Bound<'_, PyAny>, error: &str) -> PyResult<String> {
    let limit = rc_int(engine, "run_tool_precondition_error_max_chars")?;
    Ok(core::clip_error(error, limit))
}

// --- the engine's slots ------------------------------------------------------------

fn get_index(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    core::state(engine).index.into_py_any(py)
}
fn set_index(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = crate::engine::slot_attrs::engine_count(INDEX, value)?;
    core::update_state(engine, |s| s.index = value);
    Ok(())
}
fn get_calls(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    core::state(engine).calls.into_py_any(py)
}
fn set_calls(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = crate::engine::slot_attrs::engine_count(CALLS, value)?;
    core::update_state(engine, |s| s.calls = value);
    Ok(())
}
fn get_attempts(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    core::state(engine).attempts.into_py_any(py)
}
fn set_attempts(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = crate::engine::slot_attrs::engine_count(ATTEMPTS, value)?;
    core::update_state(engine, |s| s.attempts = value);
    Ok(())
}
fn get_last_error(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    core::state(engine).last_error.into_py_any(py)
}
fn set_last_error(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: Option<String> = if value.is_none() {
        None
    } else {
        Some(value.extract()?)
    };
    core::update_state(engine, |s| s.last_error = value);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    use crate::bind::leaves::add_function;
    add_function(&ns, MODULE, wrap_pyfunction!(current_entry, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(outstanding_tool, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(charge_attempt, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(observe_tool_result, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(observe_injected_result_message, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(tool_name_in_history, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(is_exhausted, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(failure_message, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(clip_error, &ns)?)?;
    for (name, get, set) in [
        (
            INDEX,
            get_index as crate::engine::slot_attrs::SlotGet,
            set_index as crate::engine::slot_attrs::SlotSet,
        ),
        (CALLS, get_calls, set_calls),
        (ATTEMPTS, get_attempts, set_attempts),
        (LAST_ERROR, get_last_error, set_last_error),
    ] {
        register_slot(
            py,
            SlotAttr {
                name,
                area: AREA,
                get,
                set,
                del: None,
            },
        )?;
    }
    Ok(())
}
