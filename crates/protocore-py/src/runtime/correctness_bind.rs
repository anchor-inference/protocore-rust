// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};
use serde_json::{Map, Value};

use protocore::runtime::events::{EventType, TurnEvent};
use protocore::runtime::telemetry;
use protocore::runtime::typed_hooks::HookOutcome;

use crate::compat::{json_to_py, py_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::runtime::events::envelope::turn_event_to_py;

fn run_id_of(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    engine.getattr("config")?.getattr("run_id")?.extract()
}

fn rc_of<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    engine.getattr("config")?.getattr("rc")
}

/// Ask the engine to write whatever it keeps of the run's correctness record.
///
/// The writer belongs to the host; an engine without one has nothing to
/// persist and the call is a no-op.
#[pyfunction]
#[pyo3(name = "persist_correctness")]
fn persist_correctness_py(engine: Bound<'_, PyAny>) -> PyResult<()> {
    let Ok(writer) = engine.getattr("persist_correctness") else {
        return Ok(());
    };
    if !writer.is_callable() {
        return Ok(());
    }
    writer.call1((engine.clone(),))?;
    Ok(())
}

/// Append one row to the run's usage ledger and report what was written.
///
/// Nothing is written while the ledger is off, and a ledger that stayed empty
/// reports nothing either — the event exists to carry the row that was just
/// added, and there is no row.
#[pyfunction]
#[pyo3(name = "commit_usage")]
#[pyo3(signature = (engine, *, kind, input_tokens=0, output_tokens=0, success, operation_id=None))]
fn commit_usage_py(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    kind: &str,
    input_tokens: i64,
    output_tokens: i64,
    success: bool,
    operation_id: Option<String>,
) -> PyResult<Py<PyAny>> {
    let rc = rc_of(&engine)?;
    if !rc.getattr("usage_ledger_enabled")?.extract::<bool>()? {
        return Ok(py.None());
    }
    let ledger = py.import("protocore.runtime.usage_ledger")?;
    let rows = PyList::new(
        py,
        engine
            .getattr("usage_rows")?
            .try_iter()?
            .collect::<PyResult<Vec<_>>>()?,
    )?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("kind", kind)?;
    kwargs.set_item("run_id", run_id_of(&engine)?)?;
    kwargs.set_item("input_tokens", input_tokens)?;
    kwargs.set_item("output_tokens", output_tokens)?;
    kwargs.set_item("success", success)?;
    kwargs.set_item("operation_id", operation_id)?;
    kwargs.set_item("rc", &rc)?;
    let appended = ledger.call_method("append_usage", (rows,), Some(&kwargs))?;
    engine.setattr("usage_rows", &appended)?;
    persist_correctness_py(engine.clone())?;
    let written: Vec<Bound<'_, PyAny>> = appended.try_iter()?.collect::<PyResult<Vec<_>>>()?;
    let Some(last) = written.last() else {
        return Ok(py.None());
    };
    let payload = match py_to_value(&last.call_method0("to_dict")?)? {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let event = TurnEvent::new(EventType::UsageCommitted, run_id_of(&engine)?, payload);
    turn_event_to_py(py, event)
}

/// Fire one typed hook and report both its verdict and the record of it.
///
/// With typed hooks off, or with no registry on the engine, the verdict is an
/// allow and nothing is recorded — a hook that was never asked did not decide
/// anything.
#[pyfunction]
#[pyo3(name = "fire_typed_hook")]
fn fire_typed_hook_py(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    name: &str,
    payload: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let rc = rc_of(&engine)?;
    let enabled: bool = rc.getattr("typed_hooks_enabled")?.extract()?;
    let registry = engine.getattr("typed_hook_registry")?;
    let facade = py.import("protocore.runtime.typed_hooks")?;
    if !enabled || registry.is_none() {
        let allowed = facade
            .getattr("HookOutcome")?
            .call1((HookOutcome::allow().decision,))?;
        return Ok((allowed, py.None()).into_pyobject(py)?.unbind().into_any());
    }
    let outcome = facade.call_method1("dispatch_hook", (registry, name, payload, &rc))?;
    let decision: String = outcome.getattr("decision")?.extract()?;
    let mut event_payload = Map::new();
    event_payload.insert("hook".to_string(), Value::from(name));
    event_payload.insert("decision".to_string(), Value::from(decision));
    let event = TurnEvent::new(EventType::HookFired, run_id_of(&engine)?, event_payload);
    Ok((outcome, turn_event_to_py(py, event)?)
        .into_pyobject(py)?
        .unbind()
        .into_any())
}

/// Record that a recovery ran for one intent, if spans are on.
#[pyfunction]
#[pyo3(name = "mark_intent_recovery")]
fn mark_intent_recovery_py(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    intent: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let events = PyList::empty(py);
    let constants = snapshot_from_py(&rc_of(&engine)?)?;
    let mut attributes: IndexMap<String, Value> = IndexMap::new();
    let tool = intent
        .getattr("tool_name")
        .ok()
        .and_then(|value| value.extract::<String>().ok())
        .unwrap_or_default();
    attributes.insert("tool".to_string(), Value::from(tool));
    let span = telemetry::start_span("tool", &constants, attributes)
        .map_err(pyo3::exceptions::PyValueError::new_err)?;
    let operation_id = intent
        .getattr("operation_id")
        .ok()
        .map(|value| value.str().map(|s| s.to_string()))
        .transpose()?
        .unwrap_or_else(|| "None".to_string());
    let Some(marked) = telemetry::mark_recovery(span, &operation_id) else {
        return Ok(events.into_any().unbind());
    };
    let recorded = py
        .import("protocore.runtime.telemetry")?
        .getattr("Span")?
        .call1((
            marked.name.clone(),
            json_to_py(
                py,
                &Value::Object(
                    marked
                        .attributes
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                ),
            )?,
        ))?;
    engine
        .getattr("spans")?
        .call_method1("append", (&recorded,))?;
    let payload = match py_to_value(&recorded.call_method0("to_dict")?)? {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let event = TurnEvent::new(EventType::RecoveryMarked, run_id_of(&engine)?, payload);
    events.append(turn_event_to_py(py, event)?)?;
    Ok(events.into_any().unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "correctness_bind",
        "protocore._native.runtime.correctness_bind",
    )?;
    m.add_function(wrap_pyfunction!(persist_correctness_py, &m)?)?;
    m.add_function(wrap_pyfunction!(commit_usage_py, &m)?)?;
    m.add_function(wrap_pyfunction!(fire_typed_hook_py, &m)?)?;
    m.add_function(wrap_pyfunction!(mark_intent_recovery_py, &m)?)?;
    Ok(())
}
