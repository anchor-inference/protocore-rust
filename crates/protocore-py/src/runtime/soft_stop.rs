// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::HashSet;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule};

use protocore::contracts::types::SYNTHETIC_RECOVERY_METADATA_KEY;
use protocore::runtime::soft_stop::{
    self, CAUSE_DEADLINE, CAUSE_MAX_TURNS, CAUSE_OUTPUT_TOKEN_BUDGET, CAUSE_PROVIDER_ERROR,
    CAUSE_TOOL_CALL_BUDGET, CAUSES, NO_TOOL_SENTINEL, REASON_FINALIZED, REASON_NOTIFIED,
    REASON_WITHDRAWN, STAGE_FINALIZED, STAGE_NONE, STAGE_NOTIFIED, STAGE_WITHDRAWN, STOP_REASON,
    SYNTHETIC_RECOVERY_SOFT_STOP,
};

use crate::compat::register_submodule;
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::tool_registry::{policy_from_py, wrap_policy};

/// Whether the scope has the wind-down turned on.
#[pyfunction]
fn is_enabled(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let rc = engine.getattr("config")?.getattr("rc")?;
    Ok(snapshot_from_py(&rc)?.soft_stop_enabled)
}

/// True once the wind-down has started, whatever stage it has reached.
#[pyfunction]
fn is_armed(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(cause(engine)?.is_some())
}

/// Which bound the run hit, or nothing when it hit none.
#[pyfunction]
fn cause(engine: Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let held = match engine.getattr("_soft_stop_cause") {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    if held.is_none() {
        return Ok(None);
    }
    let text: String = held.extract().unwrap_or_default();
    Ok(if text.is_empty() { None } else { Some(text) })
}

/// How far the wind-down has got.
#[pyfunction]
fn stage(engine: Bound<'_, PyAny>) -> PyResult<String> {
    let held = match engine.getattr("_soft_stop_stage") {
        Ok(value) => value,
        Err(_) => return Ok(STAGE_NONE.to_string()),
    };
    if held.is_none() {
        return Ok(STAGE_NONE.to_string());
    }
    Ok(held.extract().unwrap_or_else(|_| STAGE_NONE.to_string()))
}

/// True once the surface has been narrowed to the terminal tool.
#[pyfunction]
fn tools_withdrawn(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(soft_stop::tools_withdrawn(&stage(engine)?))
}

/// The tool names that survive the withdrawal.
///
/// The configured terminal tool, plus the artifact sealer while an artifact is
/// open: a run cut short in the middle of writing a long file has that file on
/// disk, complete enough to be worth keeping and unsealed, and a wind-down that
/// removed the only tool able to close it would throw the work away in the name
/// of stopping cleanly.
///
/// Empty when no terminal tool is configured. That is not a degenerate case:
/// such a run ends by writing its answer and stopping, so a surface with
/// nothing on it is the correct one.
#[pyfunction]
fn terminal_surface(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let terminal_tool: Option<String> = engine
        .getattr("config")?
        .getattr("expected_terminal_tool")?
        .extract()
        .unwrap_or(None);
    let Some(terminal_tool) = terminal_tool.filter(|name| !name.is_empty()) else {
        return Ok(PyFrozenSet::empty(py)?.into_any().unbind());
    };
    let mut names = vec![terminal_tool];
    // Asking the convergence driver whether a seal is still required keeps one
    // definition of when an artifact is open, rather than restating the
    // conditions here.
    let longfile = py.import("protocore.runtime.longfile_convergence")?;
    if longfile
        .getattr("terminal_seal_required")?
        .call1((engine,))?
        .is_truthy()?
    {
        names.push(longfile.getattr("FINALIZE_FILE_TOOL_NAME")?.extract()?);
    }
    Ok(PyFrozenSet::new(py, names)?.into_any().unbind())
}

/// Narrow a policy to `allowed` — the last word on the tool surface.
#[pyfunction]
#[pyo3(name = "restricted_policy")]
fn restricted_policy_py(
    py: Python<'_>,
    policy: Bound<'_, PyAny>,
    allowed: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let base = policy_from_py(&policy)?;
    let mut names: HashSet<String> = HashSet::new();
    for item in allowed.try_iter()? {
        names.insert(item?.extract()?);
    }
    wrap_policy(py, soft_stop::restricted_policy(&base, &names))
}

/// The notification the transcript carries, or nothing when none is configured.
#[pyfunction]
#[pyo3(name = "notification_text", signature = (engine, *, cause_name))]
fn notification_text_py(engine: Bound<'_, PyAny>, cause_name: &str) -> PyResult<String> {
    let rc = snapshot_from_py(&engine.getattr("config")?.getattr("rc")?)?;
    Ok(soft_stop::notification_text(
        &rc.soft_stop_notice_text,
        cause_name,
    ))
}

/// The state change a wind-down step reports, carrying what caused it.
#[pyfunction]
#[pyo3(name = "_state_event", signature = (engine, reason, *, cause_name, **extra))]
fn state_event_py(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    reason: &str,
    cause_name: &str,
    extra: Option<&Bound<'_, PyDict>>,
) -> PyResult<Py<PyAny>> {
    let mut carried: Vec<(String, Py<PyAny>)> = Vec::new();
    if let Some(extra) = extra {
        for (key, value) in extra.iter() {
            carried.push((key.extract()?, value.unbind()));
        }
    }
    let borrowed: Vec<(&str, Py<PyAny>)> = carried
        .iter()
        .map(|(key, value)| (key.as_str(), value.clone_ref(py)))
        .collect();
    state_event(py, engine, reason, cause_name, borrowed)
}

fn state_event(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    reason: &str,
    cause_name: &str,
    extra: Vec<(&str, Py<PyAny>)>,
) -> PyResult<Py<PyAny>> {
    let events = py.import("protocore.runtime.events")?;
    let phase: String = engine.getattr("state")?.getattr("value")?.extract()?;
    let payload = PyDict::new(py);
    payload.set_item("from", &phase)?;
    payload.set_item("to", &phase)?;
    payload.set_item("reason", reason)?;
    payload.set_item("soft_stop_cause", cause_name)?;
    for (key, value) in extra {
        payload.set_item(key, value)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "type",
        events.getattr("EventType")?.getattr("STATE_CHANGED")?,
    )?;
    kwargs.set_item("run_id", engine.getattr("config")?.getattr("run_id")?)?;
    kwargs.set_item("payload", payload)?;
    Ok(events
        .getattr("TurnEvent")?
        .call((), Some(&kwargs))?
        .unbind())
}

/// Start the wind-down. Idempotent — a second call returns no events.
///
/// Appends the notification to the conversation and narrows the surface,
/// emitting the two state changes that make both observable. The caller owns
/// the rest of the turn mechanics: granting the wind-down its turns, persisting
/// the snapshot, and rebuilding the context so the next stream sees the
/// narrowed surface.
#[pyfunction]
#[pyo3(signature = (engine, *, cause_name))]
fn enter(py: Python<'_>, engine: Bound<'_, PyAny>, cause_name: String) -> PyResult<Py<PyAny>> {
    if is_armed(engine.clone())? {
        return Ok(PyList::empty(py).into_any().unbind());
    }
    if !CAUSES.contains(&cause_name.as_str()) {
        return Err(PyValueError::new_err(format!(
            "unknown soft-stop cause: '{cause_name}'"
        )));
    }
    engine.setattr("_soft_stop_cause", &cause_name)?;
    engine.setattr("_soft_stop_stage", STAGE_NOTIFIED)?;

    let text = notification_text_py(engine.clone(), &cause_name)?;
    if !text.is_empty() {
        let types = py.import("protocore.contracts.types")?;
        let metadata = PyDict::new(py);
        metadata.set_item(
            SYNTHETIC_RECOVERY_METADATA_KEY,
            SYNTHETIC_RECOVERY_SOFT_STOP,
        )?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("role", types.getattr("MessageRole")?.getattr("user")?)?;
        kwargs.set_item(
            "content_blocks",
            PyList::new(py, [types.getattr("TextBlock")?.call1((text,))?])?,
        )?;
        kwargs.set_item("metadata", metadata)?;
        let message = types.getattr("Message")?.call((), Some(&kwargs))?;
        engine
            .getattr("history")?
            .call_method1("append", (message,))?;
    }

    let allowed = terminal_surface(py, engine.clone())?;
    let sorted = PyList::empty(py);
    for name in allowed.bind(py).try_iter()? {
        sorted.append(name?)?;
    }
    sorted.call_method0("sort")?;

    let events = PyList::empty(py);
    events.append(state_event(
        py,
        &engine,
        REASON_NOTIFIED,
        &cause_name,
        Vec::new(),
    )?)?;
    // The surface is narrowed in the same entry, not a turn later: the model's
    // very next request is the one that must not carry a working tool.
    engine.setattr("_soft_stop_stage", STAGE_WITHDRAWN)?;
    events.append(state_event(
        py,
        &engine,
        REASON_WITHDRAWN,
        &cause_name,
        vec![("allowed_tools", sorted.into_any().unbind())],
    )?)?;
    Ok(events.into_any().unbind())
}

/// Mark the wind-down complete, or return nothing when it already is.
///
/// Emitted when the run reaches its end under a soft stop — either through the
/// terminal tool or through the model simply answering and stopping.
#[pyfunction]
fn finalize(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    if !is_armed(engine.clone())? || stage(engine.clone())? == STAGE_FINALIZED {
        return Ok(py.None());
    }
    engine.setattr("_soft_stop_stage", STAGE_FINALIZED)?;
    let cause_name = cause(engine.clone())?.unwrap_or_default();
    let answered = engine.getattr("has_final_answer")?.unbind();
    state_event(
        py,
        &engine,
        REASON_FINALIZED,
        &cause_name,
        vec![("has_final_answer", answered)],
    )
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "soft_stop", "protocore._native.runtime.soft_stop")?;
    m.add("SYNTHETIC_RECOVERY_SOFT_STOP", SYNTHETIC_RECOVERY_SOFT_STOP)?;
    m.add("CAUSE_TOOL_CALL_BUDGET", CAUSE_TOOL_CALL_BUDGET)?;
    m.add("CAUSE_MAX_TURNS", CAUSE_MAX_TURNS)?;
    m.add("CAUSE_OUTPUT_TOKEN_BUDGET", CAUSE_OUTPUT_TOKEN_BUDGET)?;
    m.add("CAUSE_DEADLINE", CAUSE_DEADLINE)?;
    m.add("CAUSE_PROVIDER_ERROR", CAUSE_PROVIDER_ERROR)?;
    m.add("CAUSES", PyFrozenSet::new(m.py(), CAUSES)?)?;
    m.add("STAGE_NONE", STAGE_NONE)?;
    m.add("STAGE_NOTIFIED", STAGE_NOTIFIED)?;
    m.add("STAGE_WITHDRAWN", STAGE_WITHDRAWN)?;
    m.add("STAGE_FINALIZED", STAGE_FINALIZED)?;
    m.add("REASON_NOTIFIED", REASON_NOTIFIED)?;
    m.add("REASON_WITHDRAWN", REASON_WITHDRAWN)?;
    m.add("REASON_FINALIZED", REASON_FINALIZED)?;
    m.add("STOP_REASON", STOP_REASON)?;
    m.add("NO_TOOL_SENTINEL", NO_TOOL_SENTINEL)?;
    m.add_function(wrap_pyfunction!(is_enabled, &m)?)?;
    m.add_function(wrap_pyfunction!(is_armed, &m)?)?;
    m.add_function(wrap_pyfunction!(cause, &m)?)?;
    m.add_function(wrap_pyfunction!(stage, &m)?)?;
    m.add_function(wrap_pyfunction!(tools_withdrawn, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_surface, &m)?)?;
    m.add_function(wrap_pyfunction!(restricted_policy_py, &m)?)?;
    m.add_function(wrap_pyfunction!(notification_text_py, &m)?)?;
    m.add_function(wrap_pyfunction!(enter, &m)?)?;
    m.add_function(wrap_pyfunction!(finalize, &m)?)?;
    m.add_function(wrap_pyfunction!(state_event_py, &m)?)?;
    Ok(())
}
