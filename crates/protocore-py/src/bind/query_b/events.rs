// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The events and log lines the turn's policies emit (`query.py:439-930`,
//! `:1230`, `:1290`, `:12979`): the functions the policies' closures call,
//! called with the pin's arguments.

use protocore::runtime::query as core;
use protocore::runtime::query::recovery;
use protocore::runtime::turn_policies::run_settled::maybe_run_settled_event;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

use super::common::{event, exc as host_exc, host_cx, module, native, raise};
use crate::types::pydantic::{json_from_py, json_to_py};

/// `_policy_continue_prompt_event(engine, round_, reasoning_chars)`.
#[pyfunction]
#[pyo3(name = "_policy_continue_prompt_event")]
fn policy_continue_prompt_event(
    engine: &Bound<'_, PyAny>,
    round_: i64,
    reasoning_chars: i64,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_continue_prompt_event")?;
    event(
        engine.py(),
        recovery::continue_prompt_event(&native, round_, reasoning_chars),
    )
}

/// `_policy_reasoning_cut_event(engine, round_, control_change, reasoning_chars,
/// stream_cut_reason)`.
#[pyfunction]
#[pyo3(name = "_policy_reasoning_cut_event")]
fn policy_reasoning_cut_event(
    engine: &Bound<'_, PyAny>,
    round_: i64,
    control_change: &str,
    reasoning_chars: i64,
    stream_cut_reason: Option<&str>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_reasoning_cut_event")?;
    event(
        engine.py(),
        recovery::reasoning_cut_event(
            &native,
            round_,
            control_change,
            reasoning_chars,
            stream_cut_reason,
        ),
    )
}

/// `_policy_fallback_event(engine, advanced_to, exc, error_class)`.
#[pyfunction]
#[pyo3(name = "_policy_fallback_event")]
fn policy_fallback_event(
    engine: &Bound<'_, PyAny>,
    advanced_to: &str,
    exc: &Bound<'_, PyAny>,
    error_class: Option<&str>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_fallback_event")?;
    event(
        engine.py(),
        recovery::fallback_event(&native, advanced_to, &host_exc(exc), error_class),
    )
}

/// `_model_changed_event(engine, from_model, to_model, *, reason, exc=None,
/// error_class=None)`.
#[pyfunction]
#[pyo3(
    name = "_model_changed_event",
    signature = (engine, from_model, to_model, *, reason, exc = None, error_class = None)
)]
fn model_changed_event(
    engine: &Bound<'_, PyAny>,
    from_model: &str,
    to_model: &str,
    reason: &str,
    exc: Option<&Bound<'_, PyAny>>,
    error_class: Option<&str>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_model_changed_event")?;
    let error = exc.filter(|e| !e.is_none()).map(host_exc);
    event(
        engine.py(),
        recovery::model_change_event(
            &native,
            from_model,
            to_model,
            reason,
            error.as_ref(),
            error_class,
        ),
    )
}

/// `_policy_transient_retry_event(engine, kind, attempt, backoff_seconds, exc)`.
#[pyfunction]
#[pyo3(name = "_policy_transient_retry_event")]
fn policy_transient_retry_event(
    engine: &Bound<'_, PyAny>,
    kind: &str,
    attempt: i64,
    backoff_seconds: f64,
    exc: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_transient_retry_event")?;
    event(
        engine.py(),
        recovery::transient_retry_event(&native, kind, attempt, backoff_seconds, &host_exc(exc)),
    )
}

/// `_policy_truncation_result_event(engine, tool_call_id, message)`.
#[pyfunction]
#[pyo3(name = "_policy_truncation_result_event")]
fn policy_truncation_result_event(
    engine: &Bound<'_, PyAny>,
    tool_call_id: &str,
    message: &str,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_truncation_result_event")?;
    event(
        engine.py(),
        core::policy_truncation_result_event(&native, tool_call_id, message),
    )
}

/// `_policy_tool_use_message_stop(engine)`.
#[pyfunction]
#[pyo3(name = "_policy_tool_use_message_stop")]
fn policy_tool_use_message_stop(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_tool_use_message_stop")?;
    event(engine.py(), core::policy_tool_use_message_stop(&native))
}

/// `_policy_message_stop(engine, stop_reason)`.
#[pyfunction]
#[pyo3(name = "_policy_message_stop")]
fn policy_message_stop(engine: &Bound<'_, PyAny>, stop_reason: &str) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_message_stop")?;
    event(engine.py(), core::policy_message_stop(&native, stop_reason))
}

/// `_policy_state_change(engine, reason)`.
#[pyfunction]
#[pyo3(name = "_policy_state_change")]
fn policy_state_change(engine: &Bound<'_, PyAny>, reason: &str) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_state_change")?;
    event(engine.py(), core::policy_state_change(&native, reason))
}

/// `_policy_state_payload_event(engine, payload)`.
#[pyfunction]
#[pyo3(name = "_policy_state_payload_event")]
fn policy_state_payload_event(
    engine: &Bound<'_, PyAny>,
    payload: &Bound<'_, PyDict>,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_state_payload_event")?;
    let serde_json::Value::Object(map) = json_from_py(payload.as_any())? else {
        unreachable!("a dict reads as an object")
    };
    event(engine.py(), core::policy_state_payload_event(&native, map))
}

/// `_policy_loop_guard_event(engine, kind, nudge_index, stripped_chars)`.
#[pyfunction]
#[pyo3(name = "_policy_loop_guard_event")]
fn policy_loop_guard_event(
    engine: &Bound<'_, PyAny>,
    kind: &str,
    nudge_index: i64,
    stripped_chars: i64,
) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_policy_loop_guard_event")?;
    event(
        engine.py(),
        core::policy_loop_guard_event(&native, kind, nudge_index, stripped_chars),
    )
}

/// `_maybe_run_settled_event(engine)`: the run's `run_settled`, once.
#[pyfunction]
#[pyo3(name = "_maybe_run_settled_event")]
fn maybe_run_settled_event_py(engine: &Bound<'_, PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let native = native(engine, "_maybe_run_settled_event")?;
    maybe_run_settled_event(&native)
        .map(|e| event(engine.py(), e))
        .transpose()
}

/// `_policy_log_stream_failure(engine, exc)`.
#[pyfunction]
#[pyo3(name = "_policy_log_stream_failure")]
fn policy_log_stream_failure(engine: &Bound<'_, PyAny>, exc: &Bound<'_, PyAny>) -> PyResult<()> {
    let native = native(engine, "_policy_log_stream_failure")?;
    core::policy_log_stream_error(&native, "query.stream_failed", &host_exc(exc), false);
    Ok(())
}

/// `_policy_log_stream_crash(engine, exc)`, with the traceback.
#[pyfunction]
#[pyo3(name = "_policy_log_stream_crash")]
fn policy_log_stream_crash(engine: &Bound<'_, PyAny>, exc: &Bound<'_, PyAny>) -> PyResult<()> {
    let native = native(engine, "_policy_log_stream_crash")?;
    core::policy_log_stream_error(&native, "query.stream_crashed", &host_exc(exc), true);
    Ok(())
}

/// `_policy_commit_usage(engine, *, kind, input_tokens=0, output_tokens=0,
/// success)`: the `usage_committed` event, `None` while the ledger is off.
#[pyfunction]
#[pyo3(
    name = "_policy_commit_usage",
    signature = (engine, *, kind, input_tokens = 0, output_tokens = 0, success)
)]
fn policy_commit_usage(
    engine: &Bound<'_, PyAny>,
    kind: &str,
    input_tokens: i64,
    output_tokens: i64,
    success: bool,
) -> PyResult<Option<Py<PyAny>>> {
    let py = engine.py();
    let native = native(engine, "_policy_commit_usage")?;
    let cx = host_cx(&native);
    let committed = py
        .detach(|| {
            core::policy_commit_usage(&native, &cx, kind, input_tokens, output_tokens, success)
        })
        .map_err(|e| raise(py, e.into()))?;
    committed.map(|e| event(py, e)).transpose()
}

/// `_tokens_used_payload(engine)`: this turn's token figures.
#[pyfunction]
#[pyo3(name = "_tokens_used_payload")]
fn tokens_used_payload(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_tokens_used_payload")?;
    json_to_py(
        engine.py(),
        &core::tokens_used_payload(&native.total_usage()),
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = module(m)?;
    ns.add_function(wrap_pyfunction!(policy_continue_prompt_event, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_reasoning_cut_event, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_fallback_event, &ns)?)?;
    ns.add_function(wrap_pyfunction!(model_changed_event, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_transient_retry_event, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_truncation_result_event, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_tool_use_message_stop, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_message_stop, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_state_change, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_state_payload_event, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_loop_guard_event, &ns)?)?;
    ns.add_function(wrap_pyfunction!(maybe_run_settled_event_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_log_stream_failure, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_log_stream_crash, &ns)?)?;
    ns.add_function(wrap_pyfunction!(policy_commit_usage, &ns)?)?;
    ns.add_function(wrap_pyfunction!(tokens_used_payload, &ns)?)?;
    Ok(())
}
