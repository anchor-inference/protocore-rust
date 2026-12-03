// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.soft_stop` over `protocore::runtime::soft_stop`.

use std::collections::BTreeSet;

use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::runtime::soft_stop as core;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};
use serde_json::Map;

use crate::bind::leaves::events::turn_event_to_py;
use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::compat::convert::{FromHost, ToHost};
use crate::surface::namespace;
use crate::types::pydantic::json_from_py;

use super::common::{frozenset, logger, model, native_engine};

const MODULE: &str = "protocore.runtime.soft_stop";

/// `outcome_of(cause_name)`: a `RunOutcome` member.
#[pyfunction]
fn outcome_of(py: Python<'_>, cause_name: &str) -> PyResult<Py<PyAny>> {
    let outcome = core::outcome_of(cause_name);
    Ok(
        facade_attr(py, "protocore.contracts.outcome", "RunOutcome")?
            .call1((outcome.as_str(),))?
            .unbind(),
    )
}

/// `is_enabled(engine)`.
#[pyfunction]
fn is_enabled(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::is_enabled(&native_engine(engine)?.rc()))
}

/// `is_armed(engine)`.
#[pyfunction]
fn is_armed(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::is_armed(&native_engine(engine)?))
}

/// `cause(engine)`.
#[pyfunction]
fn cause(engine: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    Ok(core::cause(&native_engine(engine)?))
}

/// `stage(engine)`.
#[pyfunction]
fn stage(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::stage(&native_engine(engine)?))
}

/// `tools_withdrawn(engine)`.
#[pyfunction]
fn tools_withdrawn(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::tools_withdrawn(&native_engine(engine)?))
}

/// `terminal_surface(engine)`: a frozenset.
#[pyfunction]
fn terminal_surface(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let surface = core::terminal_surface(&native_engine(engine)?);
    Ok(frozenset(engine.py(), surface)?.into_any().unbind())
}

/// `restricted_policy(policy, allowed)`.
#[pyfunction]
fn restricted_policy(policy: &Bound<'_, PyAny>, allowed: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = ToolVisibilityPolicy::from_host(policy)?;
    let allowed: BTreeSet<String> = allowed
        .try_iter()?
        .map(|name| name?.extract::<String>())
        .collect::<PyResult<_>>()?;
    core::restricted_policy(&native, &allowed).to_host(policy.py())
}

/// `refusal_reason(engine)`.
#[pyfunction]
fn refusal_reason(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::refusal_reason(&native_engine(engine)?))
}

/// `refusal_message(engine, tool_name, terminal_tool)`.
#[pyfunction]
fn refusal_message(
    engine: &Bound<'_, PyAny>,
    tool_name: &str,
    terminal_tool: Option<&str>,
) -> PyResult<String> {
    Ok(core::refusal_message(
        &native_engine(engine)?,
        tool_name,
        terminal_tool,
    ))
}

/// `record_refusal(engine, tool_call_id)`.
#[pyfunction]
fn record_refusal(engine: &Bound<'_, PyAny>, tool_call_id: &str) -> PyResult<()> {
    core::record_refusal(&native_engine(engine)?, tool_call_id);
    Ok(())
}

/// `await report_refusals(engine)`.
#[pyfunction]
fn report_refusals(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    super::engine_gens::awaitable(
        engine,
        native,
        Box::new(|engine, cx| {
            Box::pin(async move {
                core::report_refusals(&engine, &cx)
                    .await
                    .map(|()| None)
                    .map_err(protocore::runtime::query_engine::TurnError::from)
            })
        }),
    )
}

/// `notification_text(engine, *, cause_name)`.
#[pyfunction]
#[pyo3(signature = (engine, *, cause_name))]
fn notification_text(engine: &Bound<'_, PyAny>, cause_name: &str) -> PyResult<String> {
    Ok(core::notification_text(
        &native_engine(engine)?.rc(),
        cause_name,
    ))
}

fn events_to_py(
    py: Python<'_>,
    events: Vec<protocore::runtime::events::TurnEvent>,
) -> PyResult<Py<PyAny>> {
    let list = PyList::empty(py);
    for event in events {
        list.append(turn_event_to_py(py, event)?)?;
    }
    Ok(list.into_any().unbind())
}

/// `enter(engine, *, cause_name, detail="", failure=None)`: a list of events.
#[pyfunction]
#[pyo3(signature = (engine, *, cause_name, detail = "", failure = None))]
fn enter(
    engine: &Bound<'_, PyAny>,
    cause_name: &str,
    detail: &str,
    failure: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let failure = match failure.filter(|f| !f.is_none()) {
        Some(failure) => Some(model(failure)?),
        None => None,
    };
    let events = core::enter(&native, cause_name, detail, failure)
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    events_to_py(engine.py(), events)
}

/// `_has_notice(engine)`.
#[pyfunction]
fn _has_notice(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::has_notice(&native_engine(engine)?.history()))
}

/// `_append_notice(engine, *, cause_name)`.
#[pyfunction]
#[pyo3(signature = (engine, *, cause_name))]
fn _append_notice(engine: &Bound<'_, PyAny>, cause_name: &str) -> PyResult<()> {
    core::append_notice(&native_engine(engine)?, cause_name);
    Ok(())
}

/// `restore(engine)`.
#[pyfunction]
fn restore(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    core::restore(&native_engine(engine)?);
    Ok(())
}

/// `leave(engine)`: how many notices were removed.
#[pyfunction]
fn leave(engine: &Bound<'_, PyAny>) -> PyResult<usize> {
    Ok(core::leave(&native_engine(engine)?))
}

/// `finalize(engine)`: the event, or `None`.
#[pyfunction]
fn finalize(engine: &Bound<'_, PyAny>) -> PyResult<Option<Py<PyAny>>> {
    core::finalize(&native_engine(engine)?)
        .map(|event| turn_event_to_py(engine.py(), event))
        .transpose()
}

/// `_state_event(engine, reason, *, cause_name, **extra)`.
#[pyfunction]
#[pyo3(signature = (engine, reason, *, cause_name, **extra))]
fn _state_event(
    engine: &Bound<'_, PyAny>,
    reason: &str,
    cause_name: &str,
    extra: Option<&Bound<'_, PyDict>>,
) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let mut fields = Map::new();
    if let Some(extra) = extra {
        for (key, value) in extra.iter() {
            fields.insert(key.extract::<String>()?, json_from_py(&value)?);
        }
    }
    let event = core::state_event(
        &native.config().run_id,
        native.state().as_str(),
        reason,
        cause_name,
        fields,
    );
    turn_event_to_py(engine.py(), event)
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(logger(py, MODULE)?),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    for (name, value) in [
        ("CAUSE_TOOL_CALL_BUDGET", core::CAUSE_TOOL_CALL_BUDGET),
        ("CAUSE_MAX_TURNS", core::CAUSE_MAX_TURNS),
        ("CAUSE_OUTPUT_TOKEN_BUDGET", core::CAUSE_OUTPUT_TOKEN_BUDGET),
        ("CAUSE_DEADLINE", core::CAUSE_DEADLINE),
        ("CAUSE_PROVIDER_ERROR", core::CAUSE_PROVIDER_ERROR),
        ("CAUSE_MODEL_NO_PROGRESS", core::CAUSE_MODEL_NO_PROGRESS),
        ("STAGE_NONE", core::STAGE_NONE),
        ("STAGE_NOTIFIED", core::STAGE_NOTIFIED),
        ("STAGE_WITHDRAWN", core::STAGE_WITHDRAWN),
        ("STAGE_FINALIZED", core::STAGE_FINALIZED),
        ("REASON_NOTIFIED", core::REASON_NOTIFIED),
        ("REASON_WITHDRAWN", core::REASON_WITHDRAWN),
        ("REASON_FINALIZED", core::REASON_FINALIZED),
        ("STOP_REASON", core::STOP_REASON),
        ("NO_TOOL_SENTINEL", core::NO_TOOL_SENTINEL),
        ("_REFUSAL_REASON_FIELD", core::REFUSAL_REASON_FIELD),
    ] {
        ns.add(name, value)?;
    }
    ns.add("CAUSES", frozenset(py, core::CAUSES)?)?;
    ns.add("FAILING_CAUSES", frozenset(py, core::FAILING_CAUSES)?)?;
    // A read-only mapping, as `MappingProxyType` of the pin.
    let reasons = PyDict::new(py);
    for (cause, reason) in core::cause_refusal_reasons() {
        reasons.set_item(cause, reason)?;
    }
    ns.add(
        "CAUSE_REFUSAL_REASONS",
        py.import("types")?
            .getattr("MappingProxyType")?
            .call1((reasons,))?,
    )?;
    ns.add("REFUSAL_REASON_UNKNOWN", core::refusal_reason_unknown())?;
    for function in [
        wrap_pyfunction!(outcome_of, &ns)?,
        wrap_pyfunction!(is_enabled, &ns)?,
        wrap_pyfunction!(is_armed, &ns)?,
        wrap_pyfunction!(cause, &ns)?,
        wrap_pyfunction!(stage, &ns)?,
        wrap_pyfunction!(tools_withdrawn, &ns)?,
        wrap_pyfunction!(terminal_surface, &ns)?,
        wrap_pyfunction!(restricted_policy, &ns)?,
        wrap_pyfunction!(notification_text, &ns)?,
        wrap_pyfunction!(refusal_reason, &ns)?,
        wrap_pyfunction!(refusal_message, &ns)?,
        wrap_pyfunction!(record_refusal, &ns)?,
        wrap_pyfunction!(report_refusals, &ns)?,
        wrap_pyfunction!(enter, &ns)?,
        wrap_pyfunction!(_has_notice, &ns)?,
        wrap_pyfunction!(_append_notice, &ns)?,
        wrap_pyfunction!(restore, &ns)?,
        wrap_pyfunction!(leave, &ns)?,
        wrap_pyfunction!(finalize, &ns)?,
        wrap_pyfunction!(_state_event, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    publish_lazy(m, MODULE, lazy)
}
