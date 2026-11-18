// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The synchronous names of the query module that act on a round: the
//! partial of a failed attempt, the repeated tail of a stream, a parked
//! call, the run's work budget, the tool metadata a dispatch stamps. Each
//! is the crate function the round calls.

use protocore::contracts::llm::LLMRequest;
use protocore::contracts::tool_registry::{
    TOOL_GROUP_RULES_GIVEN_METADATA_KEY, TOOL_GROUP_RULES_MARK_METADATA_KEY,
    TOOLS_LOADED_THIS_STEP_METADATA_KEY,
};
use protocore::ports::contract::TurnEvent;
use protocore::runtime::query::dispatch::delegation::{
    resolve_subagent_tree_permit, run_work_delegation_refusal, run_work_refusal_dispatch,
    run_work_refusal_text,
};
use protocore::runtime::query::dispatch::{
    advertised_stamp, park_pause_interrupt, replay_dispatch_state, resolve_subagent_tree_budget,
    rewrite_tool_result_events,
};
use protocore::runtime::query::helpers::synthesize_missing_tool_results;
use protocore::runtime::query::recovery::persist_partial_attempt_to_history;
use protocore::runtime::query::skills::report_skill_catalog_drift;
use protocore::runtime::query::stream::{
    StreamAttemptResult, record_step_settings, strip_stream_repeat, tool_surface_advertised_payload,
};
use protocore::runtime::tool_dispatch::ADVERTISED_TOOLS_METADATA_KEY;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyTuple};
use serde_json::Value;

use super::common::{event, host_cx, module, native, raise, tool_call as call_of};
use crate::bind::dispatch::{outcome_from_py, outcome_to_py};
use crate::bind::stream::{PyRoundContext, PyStreamAttemptResult};
use crate::compat::convert::{FromHost, facade_class, model_to_host};
use crate::types::pydantic::json_to_py;

fn turn_error(py: Python<'_>, error: protocore::runtime::query_engine::TurnError) -> PyErr {
    raise(py, error.into())
}

/// The facade's `PendingInterrupt` of one of the crate's.
fn interrupt_to_host(
    py: Python<'_>,
    interrupt: &protocore::contracts::interrupt::PendingInterrupt,
) -> PyResult<Py<PyAny>> {
    let data = json_to_py(py, &Value::Object(interrupt.to_dict()))?;
    Ok(
        facade_class(py, "protocore.contracts.interrupt.PendingInterrupt")?
            .call_method1("from_dict", (data,))?
            .unbind(),
    )
}

/// `_park_pause_interrupt(engine, tool_call_id, *, event=None, tool_name="")`.
#[pyfunction]
#[pyo3(
    name = "_park_pause_interrupt",
    signature = (engine, tool_call_id, *, event = None, tool_name = "")
)]
fn park_pause_interrupt_py(
    engine: &Bound<'_, PyAny>,
    tool_call_id: &str,
    event: Option<&Bound<'_, PyAny>>,
    tool_name: &str,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine, "_park_pause_interrupt")?;
    let event = match event.filter(|e| !e.is_none()) {
        Some(e) => Some(TurnEvent::from_host(e)?),
        None => None,
    };
    let interrupt = park_pause_interrupt(&native, tool_call_id, event.as_ref(), tool_name)
        .map_err(|e| turn_error(py, e))?;
    interrupt_to_host(py, &interrupt)
}

/// The accumulator behind a `_StreamAttemptResult` of the extension.
fn attempt_result(result: &Bound<'_, PyAny>, name: &str) -> PyResult<StreamAttemptResult> {
    let held = result
        .cast::<PyStreamAttemptResult>()
        .map_err(|_| PyTypeError::new_err(format!("{name} takes a _StreamAttemptResult")))?
        .get()
        .held();
    Ok(held.with(|r| r.clone()))
}

/// `_persist_partial_attempt_to_history(engine, stream_result)`.
#[pyfunction]
#[pyo3(name = "_persist_partial_attempt_to_history")]
fn persist_partial_attempt(
    engine: &Bound<'_, PyAny>,
    stream_result: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = engine.py();
    let native = native(engine, "_persist_partial_attempt_to_history")?;
    let result = attempt_result(stream_result, "_persist_partial_attempt_to_history")?;
    persist_partial_attempt_to_history(&native, &result).map_err(|e| turn_error(py, e))
}

/// `_strip_stream_repeat(engine, stream_result)`: the repeated tail taken
/// off the result's buffers. Any other object is read by its `text_buffer`
/// and `reasoning_buffer` and written by its fragments, as the pin does.
#[pyfunction]
#[pyo3(name = "_strip_stream_repeat")]
fn strip_stream_repeat_py(
    engine: &Bound<'_, PyAny>,
    stream_result: &Bound<'_, PyAny>,
) -> PyResult<Option<(String, i64)>> {
    let py = engine.py();
    let native = native(engine, "_strip_stream_repeat")?;
    if let Ok(held) = stream_result.cast::<PyStreamAttemptResult>() {
        let held = held.get().held();
        let mut result = held.with(|r| r.clone());
        let hit = strip_stream_repeat(&native, &mut result).map_err(|e| turn_error(py, e))?;
        if hit.is_some() {
            held.with(|r| {
                r.text_buffer = result.text_buffer;
                r.reasoning_buffer = result.reasoning_buffer;
            });
        }
        return Ok(hit);
    }
    let mut result = StreamAttemptResult {
        text_buffer: stream_result.getattr("text_buffer")?.extract()?,
        reasoning_buffer: stream_result.getattr("reasoning_buffer")?.extract()?,
        ..StreamAttemptResult::default()
    };
    let hit = strip_stream_repeat(&native, &mut result).map_err(|e| turn_error(py, e))?;
    if hit.is_some() {
        // The pin writes the fragments the buffers are joined from.
        let fragments = |text: String| {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![text]
            }
        };
        stream_result.setattr("_text_fragments", fragments(result.text_buffer))?;
        stream_result.setattr("_reasoning_fragments", fragments(result.reasoning_buffer))?;
    }
    Ok(hit)
}

/// `_policy_pair_orphan_tool_calls(engine)`: every call without a result
/// answered with a synthesized one.
#[pyfunction]
#[pyo3(name = "_policy_pair_orphan_tool_calls")]
fn policy_pair_orphan_tool_calls(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = engine.py();
    let native = native(engine, "_policy_pair_orphan_tool_calls")?;
    synthesize_missing_tool_results(&native).map_err(|e| turn_error(py, e))
}

/// `_record_step_settings(engine, request, *, tool_surface_digest, forced_tool)`.
#[pyfunction]
#[pyo3(
    name = "_record_step_settings",
    signature = (engine, request, *, tool_surface_digest, forced_tool)
)]
fn record_step_settings_py(
    engine: &Bound<'_, PyAny>,
    request: &Bound<'_, PyAny>,
    tool_surface_digest: &str,
    forced_tool: Option<&str>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine, "_record_step_settings")?;
    let request = LLMRequest::from_host(request)?;
    let mut cx = host_cx(&native);
    let settings = py
        .detach(|| {
            record_step_settings(&native, &mut cx, &request, tool_surface_digest, forced_tool)
        })
        .map_err(|e| turn_error(py, e))?;
    model_to_host(
        py,
        "protocore.contracts.step_settings.StepSettings",
        &settings,
    )
}

/// `_replay_dispatch_state(engine, tool_call, outcome)`.
#[pyfunction]
#[pyo3(name = "_replay_dispatch_state")]
fn replay_dispatch_state_py(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    outcome: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine, "_replay_dispatch_state")?;
    let call = call_of(tool_call)?;
    let crate_outcome = outcome_from_py(outcome)?;
    let cx = host_cx(&native);
    let replayed = py
        .detach(|| replay_dispatch_state(&native, &cx, &call, crate_outcome))
        .map_err(|e| turn_error(py, e))?;
    outcome_to_py(py, &outcome.getattr("tool_call")?.unbind(), replayed)
}

/// `_report_skill_catalog_drift(engine, block)`.
#[pyfunction]
#[pyo3(name = "_report_skill_catalog_drift")]
fn report_skill_catalog_drift_py(engine: &Bound<'_, PyAny>, block: &str) -> PyResult<()> {
    let native = native(engine, "_report_skill_catalog_drift")?;
    let mut cx = host_cx(&native);
    report_skill_catalog_drift(&native, &mut cx, block);
    Ok(())
}

/// `_resolve_subagent_tree_budget(engine)`: the run state's budget, minted
/// at the first fan-out.
#[pyfunction]
#[pyo3(name = "_resolve_subagent_tree_budget")]
fn resolve_subagent_tree_budget_py(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine, "_resolve_subagent_tree_budget")?;
    resolve_subagent_tree_budget(&native).map_err(|e| turn_error(py, e))?;
    // The budget the crate minted onto the run state's field, as
    // `ensure_subagent_tree_budget` puts it there; the field's object is
    // the one every later call answers.
    let state = engine.getattr("run_state")?;
    if let Ok(held) = state.cast::<crate::bind::contracts_core::run_state::PyRunScopedState>() {
        crate::bind::contracts_core::run_state::adopt_allowances(held, &native.run_state())?;
    }
    Ok(state.getattr("subagent_tree_budget")?.unbind())
}

/// `_resolve_subagent_tree_permit(engine)`: this run's permit, `None`
/// for a run dispatched under no budget.
#[pyfunction]
#[pyo3(name = "_resolve_subagent_tree_permit")]
fn resolve_subagent_tree_permit_py(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine, "_resolve_subagent_tree_permit")?;
    match resolve_subagent_tree_permit(&native).map_err(|e| turn_error(py, e))? {
        None => Ok(py.None()),
        // The object the run state holds over the permit.
        Some(_) => Ok(engine
            .getattr("run_state")?
            .getattr("subagent_tree_permit")?
            .unbind()),
    }
}

/// `_rewrite_deferred_tool_result_events(events, outcome)`.
#[pyfunction]
#[pyo3(name = "_rewrite_deferred_tool_result_events")]
fn rewrite_deferred_tool_result_events(
    events: &Bound<'_, PyAny>,
    outcome: &Bound<'_, PyAny>,
) -> PyResult<Py<PyList>> {
    let py = events.py();
    let crate_events = events
        .try_iter()?
        .map(|e| TurnEvent::from_host(&e?))
        .collect::<PyResult<Vec<_>>>()?;
    let crate_outcome = outcome_from_py(outcome)?;
    let rewritten = rewrite_tool_result_events(crate_events, &crate_outcome)
        .into_iter()
        .map(|e| event(py, e))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyList::new(py, rewritten)?.unbind())
}

/// `_run_work_delegation_refusal(engine, tool_call)`: `("", "")` for a call
/// the tree can afford.
#[pyfunction]
#[pyo3(name = "_run_work_delegation_refusal")]
fn run_work_delegation_refusal_py(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<(String, String)> {
    let py = engine.py();
    let native = native(engine, "_run_work_delegation_refusal")?;
    let call = call_of(tool_call)?;
    let cx = host_cx(&native);
    let refusal = py
        .detach(|| run_work_delegation_refusal(&native, &cx, &call))
        .map_err(|e| turn_error(py, e))?;
    Ok(refusal.unwrap_or_default())
}

/// `_run_work_refusal_text(engine, tool_call, reason)`.
#[pyfunction]
#[pyo3(name = "_run_work_refusal_text")]
fn run_work_refusal_text_py(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    reason: &str,
) -> PyResult<String> {
    let py = engine.py();
    let native = native(engine, "_run_work_refusal_text")?;
    let call = call_of(tool_call)?;
    let cx = host_cx(&native);
    py.detach(|| run_work_refusal_text(&native, &cx, &call, reason))
        .map_err(|e| turn_error(py, e))
}

/// `_run_work_refusal_dispatch(engine, tool_call, message, reason)`:
/// `([event], outcome)`.
#[pyfunction]
#[pyo3(name = "_run_work_refusal_dispatch")]
fn run_work_refusal_dispatch_py<'py>(
    engine: &Bound<'py, PyAny>,
    tool_call: &Bound<'py, PyAny>,
    message: &str,
    reason: &str,
) -> PyResult<Bound<'py, PyTuple>> {
    let py = engine.py();
    let native = native(engine, "_run_work_refusal_dispatch")?;
    let call = call_of(tool_call)?;
    let (evt, outcome) = run_work_refusal_dispatch(&native, &call, message, reason);
    let events = PyList::new(py, [event(py, evt)?])?;
    let outcome = outcome_to_py(py, &tool_call.clone().unbind(), outcome)?;
    PyTuple::new(py, [events.into_any().unbind(), outcome])
}

/// `_stamp_advertised_tools(metadata, engine, tool_name)`: the surface's
/// names onto `metadata` in place, as frozensets.
#[pyfunction]
#[pyo3(name = "_stamp_advertised_tools")]
fn stamp_advertised_tools(
    metadata: &Bound<'_, PyAny>,
    engine: &Bound<'_, PyAny>,
    tool_name: &str,
) -> PyResult<()> {
    let py = engine.py();
    let native = native(engine, "_stamp_advertised_tools")?;
    let cx = host_cx(&native);
    let stamp = py
        .detach(|| {
            let tool = cx
                .ports()
                .tools
                .get(&cx, tool_name)
                .map_err(protocore::runtime::query_engine::TurnError::from)?;
            advertised_stamp(&native, &cx, tool.as_ref(), tool_name)
        })
        .map_err(|e| turn_error(py, e))?;
    if let Some((advertised, loaded)) = stamp.advertised {
        metadata.set_item(
            ADVERTISED_TOOLS_METADATA_KEY,
            PyFrozenSet::new(py, &advertised)?,
        )?;
        metadata.set_item(
            TOOLS_LOADED_THIS_STEP_METADATA_KEY,
            PyFrozenSet::new(py, &loaded)?,
        )?;
    }
    metadata.set_item(
        TOOL_GROUP_RULES_GIVEN_METADATA_KEY,
        PyFrozenSet::new(py, &stamp.rules_given)?,
    )?;
    if let Some(mark) = stamp.rules_mark {
        metadata.set_item(TOOL_GROUP_RULES_MARK_METADATA_KEY, mark)?;
    }
    Ok(())
}

/// `_tool_surface_advertised_payload(engine, context)`: the facade's
/// `_ToolSurfaceAdvert`.
#[pyfunction]
#[pyo3(name = "_tool_surface_advertised_payload")]
fn tool_surface_advertised_payload_py(
    engine: &Bound<'_, PyAny>,
    context: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine, "_tool_surface_advertised_payload")?;
    let round = PyRoundContext::of(&native, context)?;
    let mut cx = host_cx(&native);
    let advert = py
        .detach(|| tool_surface_advertised_payload(&native, &mut cx, &round.tools))
        .map_err(|e| turn_error(py, e))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("payload", json_to_py(py, &Value::Object(advert.payload))?)?;
    kwargs.set_item("digest", advert.digest)?;
    kwargs.set_item("audience", advert.audience)?;
    kwargs.set_item("describes", advert.describes)?;
    Ok(
        facade_class(py, "protocore.runtime.query._ToolSurfaceAdvert")?
            .call((), Some(&kwargs))?
            .unbind(),
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = module(m)?;
    ns.add_function(wrap_pyfunction!(park_pause_interrupt_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(persist_partial_attempt, &ns)?)?;
    ns.add_function(wrap_pyfunction!(strip_stream_repeat_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_pair_orphan_tool_calls, &ns)?)?;
    ns.add_function(wrap_pyfunction!(record_step_settings_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(replay_dispatch_state_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(report_skill_catalog_drift_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(resolve_subagent_tree_budget_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(resolve_subagent_tree_permit_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(rewrite_deferred_tool_result_events, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_work_delegation_refusal_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_work_refusal_text_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_work_refusal_dispatch_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(stamp_advertised_tools, &ns)?)?;
    ns.add_function(wrap_pyfunction!(tool_surface_advertised_payload_py, &ns)?)?;
    Ok(())
}
