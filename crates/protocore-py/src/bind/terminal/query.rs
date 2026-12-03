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
use protocore::runtime::query_engine::{QueryEngine, TurnError};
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

/// `_count_refused_tool_call(engine, tool_call)` (`query.py:10587`).
#[pyfunction]
#[pyo3(name = "_count_refused_tool_call")]
fn count_refused_tool_call(engine: &Bound<'_, PyAny>, call: &Bound<'_, PyAny>) -> PyResult<()> {
    core::count_refused_tool_call(&native_engine(engine)?, &tool_call(call)?);
    Ok(())
}

/// `await _report_refused_tool_calls(engine)` (`query.py:10602`).
#[pyfunction]
#[pyo3(name = "_report_refused_tool_calls")]
fn report_refused_tool_calls(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    super::engine_gens::awaitable(
        engine,
        native,
        Box::new(|engine, cx| {
            Box::pin(async move {
                core::report_refused_tool_calls(&engine, &cx)
                    .await
                    .map(|()| None)
                    .map_err(TurnError::from)
            })
        }),
    )
}

/// `_terminal_only_error_message(engine, blocked_tool_name)` (`query.py:10606`).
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

/// `_run_produced_output(engine)` (`query.py:7662`): whether this round has
/// prose, a tool call, a tool result or a compaction summary of its own.
#[pyfunction]
#[pyo3(name = "_run_produced_output")]
fn run_produced_output(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    use protocore::runtime::query::policies;
    if engine
        .cast::<crate::engine::core::QueryEngineCore>()
        .is_ok()
    {
        return Ok(policies::run_produced_output(&native_engine(engine)?));
    }
    // Any other object is read as the pin reads it: its `history`.
    let history: Vec<protocore::contracts::types::Message> = engine
        .getattr("history")?
        .try_iter()?
        .map(|message| model(&message?))
        .collect::<PyResult<_>>()?;
    let messages: Vec<&protocore::contracts::types::Message> = history.iter().collect();
    Ok(policies::produced_output_in(&messages))
}

// ---- the corrective turn before finalising ------------------------------------------

/// `_maybe_inject_pre_terminal_self_verify` on an object that is not the
/// native engine, read and written as the pin reads and writes it
/// (`query.py:8063-8117`): attributes with their `getattr` defaults, the
/// trigger called with the object, the corrective appended to its
/// `history`, its `_persist_snapshot()` awaited.
struct SelfVerifyOnObject {
    engine: Py<PyAny>,
}

fn attr_or<'py>(
    obj: &Bound<'py, PyAny>,
    name: &str,
    default: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    match obj.getattr(name) {
        Ok(value) => Ok(value),
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(obj.py()) => {
            Ok(default)
        }
        Err(err) => Err(err),
    }
}

impl crate::bind::stream::driven::Machine for SelfVerifyOnObject {
    fn start(&mut self, py: Python<'_>) -> PyResult<crate::bind::stream::driven::Next> {
        use crate::bind::stream::driven::Next;
        let declined = || {
            Ok(Next::Return(
                pyo3::types::PyBool::new(py, false)
                    .to_owned()
                    .into_any()
                    .unbind(),
            ))
        };
        let engine = self.engine.bind(py);
        let config = engine.getattr("config")?;
        let rc = config.getattr("rc")?;
        if !rc
            .getattr("pre_terminal_self_verify_enabled")?
            .is_truthy()?
        {
            return declined();
        }
        let falsy = pyo3::types::PyBool::new(py, false).to_owned().into_any();
        if attr_or(engine, "_pre_terminal_self_verify_used", falsy.clone())?.is_truthy()? {
            return declined();
        }
        let zero = 0_i64.into_pyobject(py)?.into_any();
        let used = attr_or(engine, "_self_verify_extra_turns_used", zero.clone())?;
        if used.ge(rc.getattr("pre_terminal_self_verify_max_extra_turns")?)? {
            return declined();
        }
        let trigger = config.getattr("pre_terminal_self_verify_trigger")?;
        if trigger.is_none() {
            return declined();
        }
        let corrective = match trigger.call1((engine,)) {
            Ok(corrective) => corrective,
            Err(err) if err.is_instance_of::<pyo3::exceptions::PyException>(py) => {
                tracing::warn!(
                    target: MODULE,
                    "DIAG query.pre_terminal_self_verify.trigger_failed run={} error={}",
                    config.getattr("run_id")?.str()?,
                    err.value(py).str()?,
                );
                return declined();
            }
            Err(err) => return Err(err),
        };
        if !corrective.is_truthy()? {
            return declined();
        }
        engine.setattr("_pre_terminal_self_verify_used", true)?;
        let used = attr_or(engine, "_self_verify_extra_turns_used", zero)?;
        engine.setattr("_self_verify_extra_turns_used", used.add(1)?)?;
        let types = py.import("protocore.contracts.types")?;
        let text = pyo3::types::PyDict::new(py);
        text.set_item("text", corrective)?;
        let block = types.getattr("TextBlock")?.call((), Some(&text))?;
        let metadata = pyo3::types::PyDict::new(py);
        metadata.set_item(
            types.getattr("SYNTHETIC_RECOVERY_METADATA_KEY")?,
            types.getattr("SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY")?,
        )?;
        let kwargs = pyo3::types::PyDict::new(py);
        kwargs.set_item("role", types.getattr("MessageRole")?.getattr("user")?)?;
        kwargs.set_item("content_blocks", vec![block])?;
        kwargs.set_item("metadata", metadata)?;
        let message = types.getattr("Message")?.call((), Some(&kwargs))?;
        engine
            .getattr("history")?
            .call_method1("append", (message,))?;
        Ok(Next::Await(
            engine.call_method0("_persist_snapshot")?.unbind(),
        ))
    }

    fn resume(
        &mut self,
        py: Python<'_>,
        result: PyResult<Py<PyAny>>,
    ) -> PyResult<crate::bind::stream::driven::Next> {
        result?;
        let engine = self.engine.bind(py);
        let config = engine.getattr("config")?;
        tracing::warn!(
            target: MODULE,
            "DIAG query.pre_terminal_self_verify.injected run={} tenant={} turn={}",
            config.getattr("run_id")?.str()?,
            config.getattr("tenant_id")?.str()?,
            engine.call_method0("turn_id")?.str()?,
        );
        Ok(crate::bind::stream::driven::Next::Return(
            pyo3::types::PyBool::new(py, true)
                .to_owned()
                .into_any()
                .unbind(),
        ))
    }
}

/// `async _maybe_inject_pre_terminal_self_verify(engine)` (`query.py:8038`).
/// The native engine runs the crate's function as a drive of its own; any
/// other object is read as the pin reads it.
#[pyfunction]
#[pyo3(name = "_maybe_inject_pre_terminal_self_verify")]
fn maybe_inject_pre_terminal_self_verify(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = engine.py();
    if engine
        .cast::<crate::engine::core::QueryEngineCore>()
        .is_err()
    {
        let machine = SelfVerifyOnObject {
            engine: engine.clone().unbind(),
        };
        return Ok(crate::bind::stream::driven::coroutine(
            py,
            "_maybe_inject_pre_terminal_self_verify",
            machine,
        )?
        .into_any());
    }
    let native = native_engine(engine)?;
    super::engine_gens::awaitable(
        engine,
        native,
        Box::new(|engine, mut cx| {
            Box::pin(async move {
                core::maybe_inject_pre_terminal_self_verify(&engine, &mut cx)
                    .await
                    .map(|flag| Some(super::engine_gens::flag(flag)))
            })
        }),
    )
}

// ---- long-file convergence at the end of a turn -------------------------------------

/// `async for evt in _maybe_seal_longfile_at_voluntary_finish(engine)`
/// (`query.py:10178`).
#[pyfunction]
#[pyo3(name = "_maybe_seal_longfile_at_voluntary_finish")]
fn maybe_seal_longfile_at_voluntary_finish(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    super::engine_gens::events(
        engine,
        native,
        Box::new(|engine, cx| {
            Box::pin(async move {
                core::maybe_seal_longfile_at_voluntary_finish_yielding(&engine, &cx)
                    .await
                    .map(|()| None)
            })
        }),
    )
}

/// `async for item in _maybe_drive_longfile_convergence(engine)`
/// (`query.py:10310`): the events, then the `bool` sentinel.
#[pyfunction]
#[pyo3(name = "_maybe_drive_longfile_convergence")]
fn maybe_drive_longfile_convergence(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    super::engine_gens::events(
        engine,
        native,
        Box::new(|engine, cx| {
            Box::pin(async move {
                core::maybe_drive_longfile_convergence_yielding(&engine, &cx)
                    .await
                    .map(|flag| Some(super::engine_gens::flag(flag)))
            })
        }),
    )
}

/// `_history_tool_result_is_terminal(engine, tool_call_id)` (`query.py:10479`).
#[pyfunction]
#[pyo3(name = "_history_tool_result_is_terminal")]
fn history_tool_result_is_terminal(
    engine: &Bound<'_, PyAny>,
    tool_call_id: &str,
) -> PyResult<bool> {
    Ok(
        protocore::runtime::query::dispatch::history_tool_result_is_terminal(
            &native_engine(engine)?,
            tool_call_id,
        ),
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns: Bound<'_, PyModule> = namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(history_tool_result_is_terminal, &ns)?)?;
    ns.add_function(wrap_pyfunction!(
        maybe_inject_pre_terminal_self_verify,
        &ns
    )?)?;
    ns.add_function(wrap_pyfunction!(
        maybe_seal_longfile_at_voluntary_finish,
        &ns
    )?)?;
    ns.add_function(wrap_pyfunction!(maybe_drive_longfile_convergence, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_produced_output, &ns)?)?;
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
    ns.add_function(wrap_pyfunction!(count_refused_tool_call, &ns)?)?;
    ns.add_function(wrap_pyfunction!(report_refused_tool_calls, &ns)?)?;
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
