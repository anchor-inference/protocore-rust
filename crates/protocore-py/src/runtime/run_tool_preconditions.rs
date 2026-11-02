// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::contracts::types::ToolPrecondition;
use protocore::runtime::run_tool_preconditions::{self as pre, Progress};

use crate::compat::register_submodule;
use crate::contracts::types::{tool_precondition_from_py, wrap_tool_precondition};

/// The obligations a run carries, read off whatever engine the caller passed.
///
/// Read through attributes rather than off the native class, so a focused
/// fixture standing in for an engine works the way the reference lets it.
fn entries_of(engine: &Bound<'_, PyAny>) -> PyResult<Vec<ToolPrecondition>> {
    let declared = engine.getattr("config")?.getattr("tool_preconditions")?;
    let mut entries: Vec<ToolPrecondition> = Vec::new();
    for item in declared.try_iter()? {
        entries.push(tool_precondition_from_py(&item?)?);
    }
    Ok(entries)
}

fn progress_of(engine: &Bound<'_, PyAny>) -> PyResult<Progress> {
    Ok(Progress {
        index: engine.getattr("_tool_precondition_index")?.extract()?,
        calls: engine.getattr("_tool_precondition_calls")?.extract()?,
        attempts: engine.getattr("_tool_precondition_attempts")?.extract()?,
        last_error: engine.getattr("_tool_precondition_last_error")?.extract()?,
    })
}

fn write_progress(engine: &Bound<'_, PyAny>, progress: &Progress) -> PyResult<()> {
    engine.setattr("_tool_precondition_index", progress.index)?;
    engine.setattr("_tool_precondition_calls", progress.calls)?;
    engine.setattr("_tool_precondition_attempts", progress.attempts)?;
    engine.setattr("_tool_precondition_last_error", progress.last_error.clone())?;
    Ok(())
}

fn rc_int(engine: &Bound<'_, PyAny>, name: &str) -> PyResult<i64> {
    engine
        .getattr("config")?
        .getattr("rc")?
        .getattr(name)?
        .extract()
}

/// The outstanding precondition entry, or `None` when there is none.
#[pyfunction]
#[pyo3(name = "current_entry")]
fn current_entry_py(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let entries = entries_of(&engine)?;
    let progress = progress_of(&engine)?;
    match pre::current_entry(&entries, &progress) {
        None => Ok(py.None()),
        Some(entry) => wrap_tool_precondition(py, entry.clone()),
    }
}

/// The tool name to force on this turn, or `None` to force nothing.
#[pyfunction]
#[pyo3(name = "outstanding_tool")]
fn outstanding_tool_py(engine: Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let entries = entries_of(&engine)?;
    let progress = progress_of(&engine)?;
    Ok(pre::outstanding_tool(&entries, &progress))
}

/// Spend one attempt on the current entry.
#[pyfunction]
#[pyo3(name = "charge_attempt")]
#[pyo3(signature = (engine, *, error=None))]
fn charge_attempt_py(engine: Bound<'_, PyAny>, error: Option<String>) -> PyResult<()> {
    let entries = entries_of(&engine)?;
    let mut progress = progress_of(&engine)?;
    let limit = rc_int(&engine, "run_tool_precondition_error_max_chars")?;
    pre::charge_attempt(&entries, &mut progress, error.as_deref(), limit);
    write_progress(&engine, &progress)
}

/// Fold one tool result into precondition progress.
#[pyfunction]
#[pyo3(name = "observe_tool_result")]
#[pyo3(signature = (engine, tool_call, content, *, is_error))]
fn observe_tool_result_py(
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    content: &str,
    is_error: bool,
) -> PyResult<()> {
    let entries = entries_of(&engine)?;
    let mut progress = progress_of(&engine)?;
    let limit = rc_int(&engine, "run_tool_precondition_error_max_chars")?;
    let name: String = tool_call.getattr("name")?.extract()?;
    pre::observe_tool_result(&entries, &mut progress, &name, content, is_error, limit);
    write_progress(&engine, &progress)
}

/// Whether the current entry has burnt its whole attempt budget.
#[pyfunction]
#[pyo3(name = "is_exhausted")]
fn is_exhausted_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let entries = entries_of(&engine)?;
    let progress = progress_of(&engine)?;
    let max_attempts = rc_int(&engine, "run_tool_precondition_max_attempts")?;
    Ok(pre::is_exhausted(&entries, &progress, max_attempts))
}

/// Reason for an exhausted entry, naming the tool and its last error.
#[pyfunction]
#[pyo3(name = "failure_message")]
fn failure_message_py(engine: Bound<'_, PyAny>) -> PyResult<String> {
    let entries = entries_of(&engine)?;
    let progress = progress_of(&engine)?;
    Ok(pre::failure_message(&entries, &progress))
}

/// Clip a tool's error to the bound the run's constants set for it.
///
/// The text travels on the run's terminal frame and into every snapshot after
/// it, and a tool result has no length of its own.
#[pyfunction]
#[pyo3(name = "_clip_error")]
fn clip_error_py(engine: &Bound<'_, PyAny>, error: &str) -> PyResult<String> {
    let limit: i64 = engine
        .getattr("config")?
        .getattr("rc")?
        .getattr("run_tool_precondition_error_max_chars")?
        .extract()?;
    Ok(protocore::runtime::run_tool_preconditions::clip_error(
        error, limit,
    ))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "run_tool_preconditions",
        "protocore._native.runtime.run_tool_preconditions",
    )?;
    m.add_function(wrap_pyfunction!(current_entry_py, &m)?)?;
    m.add_function(wrap_pyfunction!(outstanding_tool_py, &m)?)?;
    m.add_function(wrap_pyfunction!(charge_attempt_py, &m)?)?;
    m.add_function(wrap_pyfunction!(observe_tool_result_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_exhausted_py, &m)?)?;
    m.add_function(wrap_pyfunction!(failure_message_py, &m)?)?;
    m.add_function(wrap_pyfunction!(clip_error_py, &m)?)?;
    Ok(())
}
