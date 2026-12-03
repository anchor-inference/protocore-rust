// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's counters, budgets and predicates of `protocore.runtime.query`,
//! each over the crate engine behind a native `QueryEngine`: the state the
//! turn spends and the functions it asks. Any other engine object is a
//! `TypeError` naming its class.

use protocore::contracts::llm::LlmError;
use protocore::contracts::types::ToolCall;
use protocore::runtime::query::dispatch::delegation;
use protocore::runtime::query::{compaction_round, dispatch, recovery, stream, terminal};
use protocore::runtime::query_engine::QueryEngine;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use super::common::{MODULE, host_cx, model, native, port_err, turn_err};

/// A `RunFn` of the turn's policies, called as the host calls the name:
/// on this thread, over the engine's own turn state.
fn run<T>(
    py: Python<'_>,
    engine: &QueryEngine,
    f: protocore::runtime::turn_policies::RunFn<T>,
) -> PyResult<T> {
    let cx = host_cx(engine);
    let state = engine.turn_state();
    f(&cx, state.as_ref()).map_err(|e| port_err(py, &e))
}

/// The tool calls of a list of the facade, as the crate's.
fn tool_calls(calls: &Bound<'_, PyAny>) -> PyResult<Vec<ToolCall>> {
    calls.try_iter()?.map(|call| model(&call?)).collect()
}

/// An `LLMError` of the host as the crate reads it.
fn llm_error(exc: &Bound<'_, PyAny>) -> PyResult<LlmError> {
    let py = exc.py();
    let err = crate::rt::host_error::port_error_from_py(py, PyErr::from_value(exc.clone()));
    let found: Option<&LlmError> = err
        .raised()
        .native()
        .and_then(|n| n.downcast_ref::<LlmError>());
    found.cloned().ok_or_else(|| {
        pyo3::exceptions::PyTypeError::new_err(format!(
            "expected an LLMError, got {}",
            exc.get_type()
                .name()
                .map(|n| n.to_string())
                .unwrap_or_default()
        ))
    })
}

// ---- counters of the run and the turn -------------------------------------

/// A counter's charge: `engine.<attr> += 1; return engine.<attr>`.
macro_rules! counters {
    ($($(#[$doc:meta])* $charge:ident => |$s:ident| $field:expr;)*) => {$(
        $(#[$doc])*
        #[pyfunction]
        fn $charge(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
            Ok(native(engine)?.with_state_host(|$s| {
                $field += 1;
                $field
            }))
        }
    )*};
}

counters! {
    /// `_loop_guard_nudge_count`.
    _charge_loop_guard_nudge => |s| s.loop_guard_nudge_count;
    /// `_max_output_recovery_count`.
    _charge_output_recovery => |s| s.max_output_recovery_count;
    /// `_post_tool_empty_nudge_count`.
    _charge_post_tool_nudge => |s| s.per_turn.post_tool_empty_nudge_count;
    /// `_reasoning_length_cut_count`.
    _charge_reasoning_cut_round => |s| s.reasoning_length_cut_count;
    /// `_transient_stream_retry_count`.
    _charge_transient_retry => |s| s.per_turn.transient_stream_retry_count;
    /// `_tool_call_truncated_recovery_count`.
    _charge_truncation_recovery =>
        |s| s.per_turn.tool_call_truncated_recovery_count;
    /// `_pointer_answer_repair_attempts`.
    _charge_pointer_answer_repair => |s| s.pointer_answer_repair_attempts;
}

/// `_loop_guard_nudges_spent(engine)`.
#[pyfunction]
fn _loop_guard_nudges_spent(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(native(engine)?.with_state_host(|s| s.loop_guard_nudge_count))
}

/// `_empty_rounds_spent(engine)`.
#[pyfunction]
fn _empty_rounds_spent(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(native(engine)?.with_state_host(|s| s.consecutive_empty_responses))
}

/// `_charge_empty_round(engine)`: the round counted, and the re-ask drawn
/// from the recovery budget; a refused draw reports the round as past the
/// bound.
#[pyfunction]
fn _charge_empty_round(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    let native = native(engine)?;
    run(engine.py(), &native, recovery::charge_empty_round(&native))
}

/// `_empty_completion_redrives_spent(engine)`.
#[pyfunction]
fn _empty_completion_redrives_spent(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    let native = native(engine)?;
    let cx = host_cx(&native);
    protocore::runtime::query::policies::empty_completion_redrives_spent(&native, &cx)
        .map_err(|e| port_err(engine.py(), &e))
}

/// `_charge_empty_completion_redrive(engine)`.
#[pyfunction]
fn _charge_empty_completion_redrive(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let native = native(engine)?;
    let cx = host_cx(&native);
    protocore::runtime::query::policies::charge_empty_completion_redrive(&native, &cx)
        .map_err(|e| port_err(engine.py(), &e))
}

/// `_draw_transient_retry(engine)`.
#[pyfunction]
fn _draw_transient_retry(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native(engine)?;
    run(
        engine.py(),
        &native,
        recovery::draw_transient_retry(&native),
    )
}

/// `_current_chain_rung(engine)`.
#[pyfunction]
fn _current_chain_rung(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    let native = native(engine)?;
    run(engine.py(), &native, recovery::current_chain_rung(&native))
}

/// `_current_prompt_tokens(engine)`: the calibrated size of the prompt as
/// it stands.
#[pyfunction]
fn _current_prompt_tokens(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    let native = native(engine)?;
    Ok(compaction_round::current_prompt_tokens(&native))
}

/// `_lift_proactive_suspension(engine)`.
#[pyfunction]
fn _lift_proactive_suspension(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    compaction_round::lift_proactive_suspension(&native(engine)?);
    Ok(())
}

/// `_forget_intent(engine, intent)`: the record leaves `open_intents`, by
/// identity.
#[pyfunction]
fn _forget_intent(engine: &Bound<'_, PyAny>, intent: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = engine.py();
    native(engine)?;
    let kept = PyList::empty(py);
    for item in engine.getattr("open_intents")?.try_iter()? {
        let item = item?;
        if !item.is(intent) {
            kept.append(item)?;
        }
    }
    engine.setattr("open_intents", kept)
}

/// `_charge_run_work_tokens(engine, *, input_tokens, output_tokens)`: the
/// run state's ledger (minted by `ensure_run_work_ledger` when it has none,
/// as `_resolve_run_work_ledger` does) charged with the call's usage.
#[pyfunction]
#[pyo3(signature = (engine, *, input_tokens, output_tokens))]
fn _charge_run_work_tokens(
    engine: &Bound<'_, PyAny>,
    input_tokens: &Bound<'_, PyAny>,
    output_tokens: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = engine.py();
    native(engine)?;
    let ledger = py
        .import("protocore._rs.runtime.query")?
        .getattr("_resolve_run_work_ledger")?
        .call1((engine,))?;
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("input_tokens", input_tokens)?;
    kwargs.set_item("output_tokens", output_tokens)?;
    ledger.call_method("charge_tokens", (), Some(&kwargs))?;
    Ok(())
}

// ---- the forced terminal call ------------------------------------------------

/// `_arm_forced_terminal_call(engine)`.
#[pyfunction]
fn _arm_forced_terminal_call(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(terminal::arm_forced_terminal_call(&native(engine)?))
}

/// `_forcing_this_request(engine)`.
#[pyfunction]
fn _forcing_this_request(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    terminal::forcing_this_request(&native(engine)?).map_err(|e| turn_err(engine.py(), e))
}

/// `_forced_terminal_admits(engine, tool_name)`.
#[pyfunction]
fn _forced_terminal_admits(engine: &Bound<'_, PyAny>, tool_name: &str) -> PyResult<bool> {
    Ok(terminal::forced_terminal_admits(
        &native(engine)?,
        tool_name,
    ))
}

/// `_drop_calls_a_forced_turn_does_not_admit(engine, calls)`: the calls the
/// forced mode admits, the caller's objects themselves, in order.
#[pyfunction]
fn _drop_calls_a_forced_turn_does_not_admit<'py>(
    engine: &Bound<'py, PyAny>,
    calls: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let py = engine.py();
    let native = native(engine)?;
    let given: Vec<Bound<'py, PyAny>> = calls.try_iter()?.collect::<PyResult<_>>()?;
    let read = given
        .iter()
        .map(model)
        .collect::<PyResult<Vec<ToolCall>>>()?;
    let kept = terminal::drop_calls_a_forced_turn_does_not_admit(&native, read.clone())
        .map_err(|e| turn_err(py, e))?;
    let out = PyList::empty(py);
    let mut kept = kept.iter().peekable();
    for (object, call) in given.iter().zip(&read) {
        if kept
            .peek()
            .is_some_and(|k| k.id == call.id && k.name == call.name)
        {
            kept.next();
            out.append(object)?;
        }
    }
    Ok(out)
}

/// `_forced_terminal_question_pending(engine)`.
#[pyfunction]
fn _forced_terminal_question_pending(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(terminal::forced_terminal_question_pending(&native(engine)?))
}

/// `_forced_terminal_working_again(engine)`.
#[pyfunction]
fn _forced_terminal_working_again(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(terminal::forced_terminal_working_again(&native(engine)?))
}

/// `_forced_terminal_work_requested(engine)`.
#[pyfunction]
fn _forced_terminal_work_requested(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(terminal::forced_terminal_work_requested(&native(engine)?))
}

/// `_forced_terminal_write_first_before_sealing(engine)`.
#[pyfunction]
fn _forced_terminal_write_first_before_sealing(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native(engine)?;
    let cx = host_cx(&native);
    terminal::forced_terminal_write_first_before_sealing(&native, &cx)
        .map_err(|e| port_err(engine.py(), &e))
}

/// `_forced_terminal_slot_taken(engine)`.
#[pyfunction]
fn _forced_terminal_slot_taken(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native(engine)?;
    terminal::forced_terminal_slot_taken(&native)
        .map_err(|e| port_err(engine.py(), &protocore::ports::PortError::from(e)))
}

/// `_answer_narration_split_active(engine)`.
#[pyfunction]
fn _answer_narration_split_active(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(stream::answer_narration_split_active(&native(engine)?))
}

// ---- a context-window rejection ----------------------------------------------

/// `_context_overflow_rejected_wire_cap(engine, exc)`.
#[pyfunction]
fn _context_overflow_rejected_wire_cap(
    engine: &Bound<'_, PyAny>,
    exc: &Bound<'_, PyAny>,
) -> PyResult<Option<i64>> {
    Ok(compaction_round::rejected_wire_cap(
        &native(engine)?,
        &llm_error(exc)?,
    ))
}

/// `_context_overflow_retry_cap(engine, exc)`.
#[pyfunction]
fn _context_overflow_retry_cap(
    engine: &Bound<'_, PyAny>,
    exc: &Bound<'_, PyAny>,
) -> PyResult<Option<i64>> {
    Ok(compaction_round::retry_cap(
        &native(engine)?,
        &llm_error(exc)?,
    ))
}

/// `_calibrate_from_context_rejection(engine, exc)`: the factor raised to
/// what the rejection proves; `engine.config` follows it.
#[pyfunction]
fn _calibrate_from_context_rejection(
    engine: &Bound<'_, PyAny>,
    exc: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = engine.py();
    let native = native(engine)?;
    let before = native.rc().token_estimate_calibration;
    compaction_round::calibrate_from_context_rejection(&native, &llm_error(exc)?);
    let after = native.rc().token_estimate_calibration;
    if after != before {
        let weak = py
            .import("weakref")?
            .getattr("ref")?
            .call1((engine,))?
            .unbind();
        crate::engine::host::write_calibration(py, &weak, after)?;
    }
    Ok(())
}

// ---- truncated calls -----------------------------------------------------------

/// `_is_content_mutation_truncation(engine, tool_call)`.
#[pyfunction]
fn _is_content_mutation_truncation(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let native = native(engine)?;
    let cx = host_cx(&native);
    terminal::is_content_mutation_truncation(&native, &cx, &model(tool_call)?)
        .map_err(|e| port_err(engine.py(), &e))
}

/// `_build_truncation_chunk_recovery_text(engine, truncated_tool_calls)`.
#[pyfunction]
fn _build_truncation_chunk_recovery_text(
    engine: &Bound<'_, PyAny>,
    truncated_tool_calls: &Bound<'_, PyAny>,
) -> PyResult<String> {
    let native = native(engine)?;
    let cx = host_cx(&native);
    terminal::build_truncation_chunk_recovery_text(&native, &cx, &tool_calls(truncated_tool_calls)?)
        .map_err(|e| port_err(engine.py(), &e))
}

// ---- the tool round ------------------------------------------------------------

/// `_calls_not_admitted(engine, calls, *, whole_message)`: the calls of one
/// message that may not run, each with the reason.
#[pyfunction]
#[pyo3(signature = (engine, calls, *, whole_message))]
fn _calls_not_admitted<'py>(
    engine: &Bound<'py, PyAny>,
    calls: &Bound<'py, PyAny>,
    whole_message: bool,
) -> PyResult<Bound<'py, PyDict>> {
    let refused =
        dispatch::calls_not_admitted(&native(engine)?, &tool_calls(calls)?, whole_message);
    refused_dict(engine.py(), refused)
}

/// `_admit_tool_calls(engine, calls, *, whole_message=False)`: decide which
/// calls run and hold the decision for dispatch; a copy of the refusals.
#[pyfunction]
#[pyo3(signature = (engine, calls, *, whole_message = false))]
fn _admit_tool_calls<'py>(
    engine: &Bound<'py, PyAny>,
    calls: &Bound<'py, PyAny>,
    whole_message: bool,
) -> PyResult<Bound<'py, PyDict>> {
    let refused = dispatch::admit_tool_calls(&native(engine)?, &tool_calls(calls)?, whole_message);
    refused_dict(engine.py(), refused)
}

fn refused_dict(
    py: Python<'_>,
    refused: indexmap::IndexMap<String, String>,
) -> PyResult<Bound<'_, PyDict>> {
    let out = PyDict::new(py);
    for (id, reason) in refused {
        out.set_item(id, reason)?;
    }
    Ok(out)
}

/// `_carry_message_calls(engine)`.
#[pyfunction]
fn _carry_message_calls(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    dispatch::carry_message_calls(&native(engine)?);
    Ok(())
}

/// `_hold_message_calls(engine)`.
#[pyfunction]
fn _hold_message_calls(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    dispatch::hold_message_calls(&native(engine)?);
    Ok(())
}

/// `_release_message_calls(engine)`.
#[pyfunction]
fn _release_message_calls(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    dispatch::release_message_calls(&native(engine)?);
    Ok(())
}

/// `_wind_down_refuses_every_call(engine, calls)`.
#[pyfunction]
fn _wind_down_refuses_every_call(
    engine: &Bound<'_, PyAny>,
    calls: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    Ok(dispatch::wind_down_refuses_every_call(
        &native(engine)?,
        &tool_calls(calls)?,
    ))
}

/// `_delegation_tool(engine, tool_call)`: the registered tool when it
/// answers the delegation contract, else `None`.
#[pyfunction]
fn _delegation_tool(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Option<Py<PyAny>>> {
    let py = engine.py();
    let native = native(engine)?;
    let cx = host_cx(&native);
    let call: ToolCall = model(tool_call)?;
    if delegation::delegation_tool(&cx, &call)
        .map_err(|e| turn_err(py, e))?
        .is_none()
    {
        return Ok(None);
    }
    Ok(Some(
        engine
            .getattr("tools")?
            .call_method1("get", (call.name.as_str(),))?
            .unbind(),
    ))
}

/// `_charge_child_run_start(engine, tool_call)`.
#[pyfunction]
fn _charge_child_run_start(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Option<Py<PyAny>>> {
    let py = engine.py();
    let native = native(engine)?;
    let cx = host_cx(&native);
    match delegation::charge_child_run_start(&native, &cx, &model(tool_call)?)
        .map_err(|e| turn_err(py, e))?
    {
        Some(grant) => Ok(Some(
            crate::bind::leaves::budgets::PyChildRunGrant::from_core(py, grant)?.into_any(),
        )),
        None => Ok(None),
    }
}

/// `_dispatch_outcome_is_terminal(outcome, *, engine, tool_name)`.
#[pyfunction]
#[pyo3(signature = (outcome, *, engine, tool_name))]
fn _dispatch_outcome_is_terminal(
    outcome: &Bound<'_, PyAny>,
    engine: &Bound<'_, PyAny>,
    tool_name: &str,
) -> PyResult<bool> {
    let native = native(engine)?;
    if outcome.is_none() {
        return Ok(false);
    }
    let outcome = crate::bind::dispatch::outcome_from_py(outcome)?;
    Ok(dispatch::dispatch_outcome_is_terminal(
        &native, tool_name, &outcome,
    ))
}

/// `_invocation_record(engine, tool_call, intent, *, outcome=None)`.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, intent, *, outcome = None))]
fn _invocation_record(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    intent: &Bound<'_, PyAny>,
    outcome: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    use crate::compat::convert::ToHost;
    let py = engine.py();
    let native = native(engine)?;
    let record = crate::bind::dispatch::intent_record_of(intent)?;
    let outcome = match outcome.filter(|o| !o.is_none()) {
        Some(o) => Some(crate::bind::dispatch::outcome_from_py(o)?),
        None => None,
    };
    dispatch::invocation_record(&native, &model(tool_call)?, &record, outcome.as_ref()).to_host(py)
}

/// `_ingest_tool_evidence(engine, outcome)`: the same outcome when it
/// carries no evidence, or one failed closed when the ledger refuses it.
#[pyfunction]
fn _ingest_tool_evidence(
    engine: &Bound<'_, PyAny>,
    outcome: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine)?;
    if !outcome.getattr("evidence_records")?.is_truthy()? {
        return Ok(outcome.clone().unbind());
    }
    let read = crate::bind::dispatch::outcome_from_py(outcome)?;
    let ingested = dispatch::ingest_tool_evidence(&native, read.clone());
    if ingested.is_error == read.is_error && ingested.content == read.content {
        return Ok(outcome.clone().unbind());
    }
    let call = outcome.getattr("tool_call")?.unbind();
    crate::bind::dispatch::outcome_to_py(py, &call, ingested)
}

/// `_circuit_breaker_track_and_maybe_trip(engine, tool_call, outcome)`.
#[pyfunction]
fn _circuit_breaker_track_and_maybe_trip(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    outcome: &Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let native = native(engine)?;
    let outcome = crate::bind::dispatch::outcome_from_py(outcome)?;
    Ok(dispatch::circuit_breaker_track_and_maybe_trip(
        &native,
        &model(tool_call)?,
        &outcome,
    ))
}

/// `_activate_rules_from_tool(engine, tool_call)`: the rule paths the touch
/// activates; those it newly activated are left on
/// `engine._pending_rules_activated`.
#[pyfunction]
fn _activate_rules_from_tool(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = engine.py();
    let native = native(engine)?;
    let cx = host_cx(&native);
    let newly = protocore::runtime::query::skills::activate_rules_from_tool(
        &native,
        &cx,
        &model(tool_call)?,
    )
    .map_err(|e| turn_err(py, e))?;
    if !newly.is_empty() {
        engine.setattr("_pending_rules_activated", PyList::new(py, newly)?)?;
    }
    Ok(())
}

/// `_build_replay_metadata(engine, tool_name)`: the `ToolContext.metadata`
/// a replayed call's context carries.
#[pyfunction]
fn _build_replay_metadata(engine: &Bound<'_, PyAny>, tool_name: &str) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine)?;
    let cx = host_cx(&native);
    let metadata =
        dispatch::replay_metadata(&native, &cx, tool_name).map_err(|e| turn_err(py, e))?;
    Ok(crate::compat::convert::meta_map_to_host(py, metadata)?
        .into_any()
        .unbind())
}

/// `_lifecycle_registry(engine)`: the engine's `lifecycle_hooks` when the
/// crate's `correctness_bind::lifecycle_registry` finds the seam live, else
/// `None`.
#[pyfunction]
fn _lifecycle_registry(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    let native = native(engine)?;
    let cx = host_cx(&native);
    let host = protocore::runtime::query::EngineCorrectness {
        engine: &native,
        cx: &cx,
    };
    if protocore::runtime::correctness_bind::lifecycle_registry(&host).is_none() {
        return Ok(py.None());
    }
    Ok(engine.getattr("lifecycle_hooks")?.unbind())
}

/// `_effective_policies(engine)`: the core set, with the host's installed
/// set merged in by name.
#[pyfunction]
fn _effective_policies(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    native(engine)?;
    let core = py
        .import("protocore._rs.runtime.query")?
        .getattr("_CORE_TURN_POLICIES")?;
    let installed = engine.getattr("turn_policies")?;
    if installed.is_none() {
        return Ok(core.unbind());
    }
    Ok(core.call_method1("merged_with", (installed,))?.unbind())
}

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    for function in [
        wrap_pyfunction!(_loop_guard_nudges_spent, ns)?,
        wrap_pyfunction!(_charge_loop_guard_nudge, ns)?,
        wrap_pyfunction!(_charge_output_recovery, ns)?,
        wrap_pyfunction!(_charge_post_tool_nudge, ns)?,
        wrap_pyfunction!(_charge_reasoning_cut_round, ns)?,
        wrap_pyfunction!(_charge_transient_retry, ns)?,
        wrap_pyfunction!(_charge_truncation_recovery, ns)?,
        wrap_pyfunction!(_charge_pointer_answer_repair, ns)?,
        wrap_pyfunction!(_empty_rounds_spent, ns)?,
        wrap_pyfunction!(_charge_empty_round, ns)?,
        wrap_pyfunction!(_empty_completion_redrives_spent, ns)?,
        wrap_pyfunction!(_charge_empty_completion_redrive, ns)?,
        wrap_pyfunction!(_draw_transient_retry, ns)?,
        wrap_pyfunction!(_current_chain_rung, ns)?,
        wrap_pyfunction!(_current_prompt_tokens, ns)?,
        wrap_pyfunction!(_lift_proactive_suspension, ns)?,
        wrap_pyfunction!(_forget_intent, ns)?,
        wrap_pyfunction!(_charge_run_work_tokens, ns)?,
        wrap_pyfunction!(_arm_forced_terminal_call, ns)?,
        wrap_pyfunction!(_forcing_this_request, ns)?,
        wrap_pyfunction!(_forced_terminal_admits, ns)?,
        wrap_pyfunction!(_drop_calls_a_forced_turn_does_not_admit, ns)?,
        wrap_pyfunction!(_forced_terminal_question_pending, ns)?,
        wrap_pyfunction!(_forced_terminal_working_again, ns)?,
        wrap_pyfunction!(_forced_terminal_work_requested, ns)?,
        wrap_pyfunction!(_forced_terminal_write_first_before_sealing, ns)?,
        wrap_pyfunction!(_forced_terminal_slot_taken, ns)?,
        wrap_pyfunction!(_answer_narration_split_active, ns)?,
        wrap_pyfunction!(_context_overflow_rejected_wire_cap, ns)?,
        wrap_pyfunction!(_context_overflow_retry_cap, ns)?,
        wrap_pyfunction!(_calibrate_from_context_rejection, ns)?,
        wrap_pyfunction!(_is_content_mutation_truncation, ns)?,
        wrap_pyfunction!(_build_truncation_chunk_recovery_text, ns)?,
        wrap_pyfunction!(_calls_not_admitted, ns)?,
        wrap_pyfunction!(_admit_tool_calls, ns)?,
        wrap_pyfunction!(_carry_message_calls, ns)?,
        wrap_pyfunction!(_hold_message_calls, ns)?,
        wrap_pyfunction!(_release_message_calls, ns)?,
        wrap_pyfunction!(_wind_down_refuses_every_call, ns)?,
        wrap_pyfunction!(_delegation_tool, ns)?,
        wrap_pyfunction!(_charge_child_run_start, ns)?,
        wrap_pyfunction!(_dispatch_outcome_is_terminal, ns)?,
        wrap_pyfunction!(_invocation_record, ns)?,
        wrap_pyfunction!(_ingest_tool_evidence, ns)?,
        wrap_pyfunction!(_circuit_breaker_track_and_maybe_trip, ns)?,
        wrap_pyfunction!(_activate_rules_from_tool, ns)?,
        wrap_pyfunction!(_build_replay_metadata, ns)?,
        wrap_pyfunction!(_lifecycle_registry, ns)?,
        wrap_pyfunction!(_effective_policies, ns)?,
    ] {
        crate::bind::leaves::add_function(ns, MODULE, function)?;
    }
    Ok(())
}
