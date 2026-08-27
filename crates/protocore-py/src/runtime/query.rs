// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bindings for the turn loop's own decisions.
//!
//! Only the decisions are here so far. The orchestration around them — the
//! stream, the dispatch rounds, the recovery paths — is still the reference's,
//! so this module is not yet the whole of what a facade would need to
//! re-export.

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyFrozenSet, PyList, PyModule, PyTuple};
use serde_json::Value;

use protocore::contracts::llm::ProviderDeltaKind;
use protocore::contracts::types::BlockVisibility;
use protocore::runtime::query as loop_decisions;

use crate::compat::{facade_member, py_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::types::{message_from_py, message_to_py};
use crate::runtime::context::compaction::messages_from_py;

/// Read a call's arguments as data, whichever way the caller carries them.
fn arguments_of(tool_call: &Bound<'_, PyAny>) -> PyResult<IndexMap<String, Value>> {
    let Ok(arguments) = tool_call.getattr("arguments") else {
        return Ok(IndexMap::new());
    };
    Ok(match py_to_value(&arguments)? {
        Value::Object(map) => map.into_iter().collect(),
        _ => IndexMap::new(),
    })
}

/// May this failure be answered by moving to the next provider?
#[pyfunction]
#[pyo3(name = "_reason_permits_provider_advance_from")]
#[pyo3(signature = (is_rate_limit_or_timeout, classified_reason))]
fn reason_permits_provider_advance_py(
    is_rate_limit_or_timeout: bool,
    classified_reason: &str,
) -> bool {
    loop_decisions::reason_permits_provider_advance(is_rate_limit_or_timeout, classified_reason)
}

/// How long to wait before the `attempt`-th retry of a transient failure.
#[pyfunction]
#[pyo3(name = "_transient_retry_backoff_seconds_from")]
#[pyo3(signature = (rc, attempt, retry_after_seconds=None))]
fn transient_retry_backoff_seconds_py(
    rc: Bound<'_, PyAny>,
    attempt: i64,
    retry_after_seconds: Option<f64>,
) -> PyResult<f64> {
    Ok(loop_decisions::transient_retry_backoff_seconds(
        &snapshot_from_py(&rc)?,
        attempt,
        retry_after_seconds,
    ))
}

/// Where this content block belongs in the reader's prose stream.
#[pyfunction]
#[pyo3(name = "_content_block_visibility")]
#[pyo3(signature = (kind, *, tool_interleaved, narration_prefix=false))]
fn content_block_visibility_py(
    py: Python<'_>,
    kind: Bound<'_, PyAny>,
    tool_interleaved: bool,
    narration_prefix: bool,
) -> PyResult<Py<PyAny>> {
    let named: String = kind.str()?.extract()?;
    let kind = if named.ends_with("thinking") {
        ProviderDeltaKind::Thinking
    } else {
        ProviderDeltaKind::Text
    };
    let visibility =
        loop_decisions::content_block_visibility(kind, tool_interleaved, narration_prefix);
    let member = match visibility {
        BlockVisibility::Collapsed => "COLLAPSED",
        BlockVisibility::Public => "PUBLIC",
        BlockVisibility::Hidden => "HIDDEN",
        BlockVisibility::Debug => "DEBUG",
    };
    facade_member(py, "protocore.runtime.events", "BlockVisibility", member)
}

/// Whether this run's assistant text may be split at its leading narration.
#[pyfunction]
#[pyo3(name = "_answer_narration_split_active_from")]
#[pyo3(signature = (rc, run_delegated))]
fn answer_narration_split_active_py(rc: Bound<'_, PyAny>, run_delegated: bool) -> PyResult<bool> {
    Ok(loop_decisions::answer_narration_split_active(
        &snapshot_from_py(&rc)?,
        run_delegated,
    ))
}

/// Split `text` into leading narration and answer, once that is knowable.
#[pyfunction]
#[pyo3(name = "_settled_narration_split_from")]
#[pyo3(signature = (rc, text, *, complete))]
fn settled_narration_split_py(
    py: Python<'_>,
    rc: Bound<'_, PyAny>,
    text: &str,
    complete: bool,
) -> PyResult<Py<PyAny>> {
    match loop_decisions::settled_narration_split(&snapshot_from_py(&rc)?, text, complete) {
        None => Ok(py.None()),
        Some(split) => Ok(split.into_pyobject(py)?.unbind().into_any()),
    }
}

/// Build the stored text block or blocks for one assistant message's prose.
#[pyfunction]
#[pyo3(name = "_split_answer_text_blocks")]
fn split_answer_text_blocks_py(
    py: Python<'_>,
    text: &str,
    narration_prefix_chars: i64,
) -> PyResult<Py<PyAny>> {
    let cut = usize::try_from(narration_prefix_chars).unwrap_or(0);
    let blocks = loop_decisions::split_answer_text_blocks(text, cut);
    let out = PyList::empty(py);
    for block in blocks {
        out.append(crate::contracts::types::block_to_py(py, &block)?)?;
    }
    Ok(out.into_any().unbind())
}

/// Whether this tool call guarantees the run has another turn to come.
#[pyfunction]
#[pyo3(name = "_tool_call_continues_run_from")]
#[pyo3(signature = (expected_terminal, tool_name))]
fn tool_call_continues_run_py(
    expected_terminal: Option<String>,
    tool_name: Option<String>,
) -> bool {
    loop_decisions::tool_call_continues_run(expected_terminal.as_deref(), tool_name.as_deref())
}

/// Strip the legacy namespace prefix from a tool name.
#[pyfunction]
#[pyo3(name = "_strip_tool_name_prefix")]
fn strip_tool_name_prefix_py(name: &str) -> String {
    loop_decisions::strip_tool_name_prefix(name).to_string()
}

/// Whether `name` is the configured terminal tool.
#[pyfunction]
#[pyo3(name = "_is_terminal_tool_name")]
fn is_terminal_tool_name_py(name: Bound<'_, PyAny>, terminal_tool: &str) -> bool {
    name.extract::<String>()
        .map(|name| loop_decisions::is_terminal_tool_name(&name, terminal_tool))
        .unwrap_or(false)
}

/// Whether this block is tool activity that is real work rather than the gate.
#[pyfunction]
#[pyo3(name = "_is_non_terminal_tool_activity")]
fn is_non_terminal_tool_activity_py(
    block: Bound<'_, PyAny>,
    terminal_tool: &str,
) -> PyResult<bool> {
    let Ok(read) = crate::contracts::types::block_from_py(&block) else {
        return Ok(false);
    };
    Ok(loop_decisions::is_non_terminal_tool_activity(
        &read,
        terminal_tool,
    ))
}

/// A bounded reason suffix, or nothing when the reason is not safe to echo.
#[pyfunction]
#[pyo3(name = "_safe_finalization_reason_suffix")]
fn safe_finalization_reason_suffix_py(reason: Bound<'_, PyAny>) -> PyResult<String> {
    let value = py_to_value(&reason).unwrap_or(Value::Null);
    Ok(loop_decisions::safe_finalization_reason_suffix(Some(&value)))
}

/// The tool-result content, with a finalize hint when the tool gave up.
#[pyfunction]
#[pyo3(name = "_tool_result_content_with_finalization_hint_from")]
#[pyo3(signature = (content, metadata))]
fn tool_result_content_with_finalization_hint_py(
    content: &str,
    metadata: Bound<'_, PyAny>,
) -> PyResult<String> {
    let carried: IndexMap<String, Value> = match py_to_value(&metadata)? {
        Value::Object(map) => map.into_iter().collect(),
        _ => IndexMap::new(),
    };
    Ok(loop_decisions::tool_result_content_with_finalization_hint(
        content, &carried,
    ))
}

/// The path and content length a write call carries, or nothing.
#[pyfunction]
#[pyo3(name = "_parse_write_call")]
fn parse_write_call_py(py: Python<'_>, arguments_json: &str) -> PyResult<Py<PyAny>> {
    match loop_decisions::parse_write_call(arguments_json) {
        None => Ok(py.None()),
        Some((path, chars)) => Ok((path, chars).into_pyobject(py)?.unbind().into_any()),
    }
}

/// Whether `answer` refers the reader to `path`.
#[pyfunction]
#[pyo3(name = "_answer_names_file")]
fn answer_names_file_py(answer: &str, path: &str) -> bool {
    loop_decisions::answer_names_file(answer, path)
}

/// The REAL file-target of a truncated mutation call, or nothing.
#[pyfunction]
#[pyo3(name = "_truncated_call_state_path")]
fn truncated_call_state_path_py(tool_call: Bound<'_, PyAny>) -> PyResult<Option<String>> {
    Ok(loop_decisions::truncated_call_state_path(&arguments_of(
        &tool_call,
    )?))
}

/// The file-target to show the model, with a placeholder as the last resort.
#[pyfunction]
#[pyo3(name = "_truncated_call_path")]
fn truncated_call_path_py(tool_call: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(loop_decisions::truncated_call_path(&arguments_of(
        &tool_call,
    )?))
}

/// The ordered, de-duplicated paths of a batch of truncated calls.
#[pyfunction]
#[pyo3(name = "_truncated_call_paths")]
fn truncated_call_paths_py(py: Python<'_>, tool_calls: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let mut batch: Vec<IndexMap<String, Value>> = Vec::new();
    for item in tool_calls.try_iter()? {
        batch.push(arguments_of(&item?)?);
    }
    Ok(PyList::new(py, loop_decisions::truncated_call_paths(&batch))?
        .into_any()
        .unbind())
}

/// The recoverable partial body of a truncated chunkable write.
#[pyfunction]
#[pyo3(name = "_salvage_truncated_content")]
fn salvage_truncated_content_py(tool_call: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(loop_decisions::salvage_truncated_content(&arguments_of(
        &tool_call,
    )?))
}

/// The header budget for a repeat truncation before any chunk was written.
#[pyfunction]
#[pyo3(name = "_lowered_header_budget")]
fn lowered_header_budget_py(rc: Bound<'_, PyAny>, prior_prompts: i64) -> PyResult<i64> {
    Ok(loop_decisions::lowered_header_budget(
        &snapshot_from_py(&rc)?,
        prior_prompts,
    ))
}

/// The stripped terminal-answer body a call carries.
#[pyfunction]
#[pyo3(name = "_terminal_candidate_message")]
fn terminal_candidate_message_py(tool_call: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(loop_decisions::terminal_candidate_message(&arguments_of(
        &tool_call,
    )?))
}

/// A stable content hash of a preserved draft, for the record only.
#[pyfunction]
#[pyo3(name = "_terminal_candidate_hash")]
fn terminal_candidate_hash_py(message: &str) -> String {
    loop_decisions::terminal_candidate_hash(message)
}

/// Whether operator-supplied metadata may not set or shadow this key.
#[pyfunction]
#[pyo3(name = "_is_runtime_internal_metadata_key")]
fn is_runtime_internal_metadata_key_py(key: &str) -> bool {
    loop_decisions::is_runtime_internal_metadata_key(key)
}

/// The corrective turn for a tool the breaker took away.
#[pyfunction]
#[pyo3(name = "_circuit_breaker_corrective_text")]
fn circuit_breaker_corrective_text_py(tool_name: &str) -> String {
    loop_decisions::circuit_breaker_corrective_text(tool_name)
}

/// Concatenate the system sections into one leading message.
#[pyfunction]
#[pyo3(name = "_prepend_system_sections")]
fn prepend_system_sections_py(
    py: Python<'_>,
    sections: Vec<String>,
    messages: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let read = messages_from_py(&messages)?;
    let out = PyList::empty(py);
    for message in loop_decisions::prepend_system_sections(&sections, &read) {
        out.append(message_to_py(py, message)?)?;
    }
    Ok(out.into_any().unbind())
}

/// Return a pairing-valid, correctly ordered copy of `messages`.
#[pyfunction]
#[pyo3(name = "_repair_outbound_tool_pairing")]
#[pyo3(signature = (messages, *, placeholder))]
fn repair_outbound_tool_pairing_py(
    py: Python<'_>,
    messages: Bound<'_, PyAny>,
    placeholder: &str,
) -> PyResult<Py<PyAny>> {
    let originals: Vec<Py<PyAny>> = messages
        .try_iter()?
        .map(|item| item.map(Bound::unbind))
        .collect::<PyResult<Vec<_>>>()?;
    let read: Vec<protocore::contracts::types::Message> = originals
        .iter()
        .map(|item| message_from_py(item.bind(py)))
        .collect::<PyResult<Vec<_>>>()?;
    let out = PyList::empty(py);
    for message in loop_decisions::repair_outbound_tool_pairing(&read, placeholder) {
        // An unchanged message is handed back as the caller's own object, the
        // way a frozen record is reused rather than rebuilt.
        match read.iter().position(|held| held == &message) {
            Some(index) => out.append(originals[index].bind(py))?,
            None => out.append(message_to_py(py, message)?)?,
        }
    }
    Ok(out.into_any().unbind())
}

/// Move every non-leading system message to the user role.
#[pyfunction]
#[pyo3(name = "_normalize_outbound_system_messages")]
fn normalize_outbound_system_messages_py(
    py: Python<'_>,
    messages: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let originals: Vec<Py<PyAny>> = messages
        .try_iter()?
        .map(|item| item.map(Bound::unbind))
        .collect::<PyResult<Vec<_>>>()?;
    let read: Vec<protocore::contracts::types::Message> = originals
        .iter()
        .map(|item| message_from_py(item.bind(py)))
        .collect::<PyResult<Vec<_>>>()?;
    let (rewritten, converted) = loop_decisions::normalize_outbound_system_messages(&read);
    let out = PyList::empty(py);
    for (index, message) in rewritten.into_iter().enumerate() {
        if message == read[index] {
            out.append(originals[index].bind(py))?;
        } else {
            out.append(message_to_py(py, message)?)?;
        }
    }
    Ok((out, converted).into_pyobject(py)?.unbind().into_any())
}

/// Insert a synthetic failed result for every call that has none.
#[pyfunction]
#[pyo3(name = "_synthesize_missing_tool_results")]
#[pyo3(signature = (history, *, error_content))]
fn synthesize_missing_tool_results_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
    error_content: &str,
) -> PyResult<i64> {
    let read = messages_from_py(&history)?;
    let (rebuilt, inserted) =
        loop_decisions::synthesize_missing_tool_results(&read, error_content);
    if inserted == 0 {
        return Ok(0);
    }
    // The reference rewrites the caller's own list in place, so a holder of it
    // sees the pairing it now has.
    let replacement = PyList::empty(py);
    for message in rebuilt {
        replacement.append(message_to_py(py, message)?)?;
    }
    history.set_item(
        pyo3::types::PySlice::new(py, 0, isize::MAX, 1),
        replacement,
    )?;
    Ok(inserted)
}

/// Every skill name a text triggers, in the order it names them.
#[pyfunction]
#[pyo3(name = "_triggered_command_names")]
fn triggered_command_names_py(py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
    Ok(PyList::new(py, loop_decisions::triggered_command_names(text))?
        .into_any()
        .unbind())
}

/// Whether THIS run has already produced a substantive visible answer.
#[pyfunction]
#[pyo3(name = "_run_has_final_answer_from")]
fn run_has_final_answer_py(history: Bound<'_, PyAny>) -> PyResult<bool> {
    let read = messages_from_py(&history)?;
    Ok(loop_decisions::run_has_final_answer(
        read.iter().filter(|m| loop_decisions::is_this_run_model_turn(m)),
    ))
}

/// Whether the run already has substantive prose AFTER its latest real work.
#[pyfunction]
#[pyo3(name = "_has_visible_assistant_prose_after_work_from")]
fn has_visible_assistant_prose_after_work_py(
    history: Bound<'_, PyAny>,
    terminal_tool: &str,
    min_chars: i64,
) -> PyResult<bool> {
    let read = messages_from_py(&history)?;
    Ok(loop_decisions::has_visible_assistant_prose_after_work(
        &read,
        terminal_tool,
        min_chars,
    ))
}

/// The visible prose this run delivered as its answer, joined.
#[pyfunction]
#[pyo3(name = "_visible_answer_after_work_from")]
fn visible_answer_after_work_py(
    history: Bound<'_, PyAny>,
    terminal_tool: &str,
) -> PyResult<String> {
    let read = messages_from_py(&history)?;
    Ok(loop_decisions::visible_answer_after_work(&read, terminal_tool))
}

/// The tool whose call carries `tool_call_id`.
#[pyfunction]
#[pyo3(name = "_tool_name_for_call_id_from")]
fn tool_name_for_call_id_py(
    history: Bound<'_, PyAny>,
    tool_call_id: &str,
) -> PyResult<Option<String>> {
    let read = messages_from_py(&history)?;
    Ok(loop_decisions::tool_name_for_call_id(&read, tool_call_id))
}

/// Whether the transcript already carries a result for this call.
#[pyfunction]
#[pyo3(name = "_history_has_tool_result_from")]
fn history_has_tool_result_py(history: Bound<'_, PyAny>, tool_call_id: &str) -> PyResult<bool> {
    let read = messages_from_py(&history)?;
    Ok(loop_decisions::history_has_tool_result(&read, tool_call_id))
}

/// Whether THIS run has a successful terminal tool result.
#[pyfunction]
#[pyo3(name = "_history_has_terminal_tool_result_from")]
#[pyo3(signature = (history, expected_terminal=None))]
fn history_has_terminal_tool_result_py(
    history: Bound<'_, PyAny>,
    expected_terminal: Option<String>,
) -> PyResult<bool> {
    let read = messages_from_py(&history)?;
    Ok(loop_decisions::history_has_terminal_tool_result(
        &read,
        expected_terminal.as_deref(),
    ))
}

/// Whether the result just appended for this call is a terminal one.
#[pyfunction]
#[pyo3(name = "_history_tool_result_is_terminal_from")]
#[pyo3(signature = (history, tool_call_id, expected_terminal=None))]
fn history_tool_result_is_terminal_py(
    history: Bound<'_, PyAny>,
    tool_call_id: &str,
    expected_terminal: Option<String>,
) -> PyResult<bool> {
    let read = messages_from_py(&history)?;
    Ok(loop_decisions::history_tool_result_is_terminal(
        &read,
        tool_call_id,
        expected_terminal.as_deref(),
    ))
}

/// What the model reads when the wind-down refuses a non-terminal call.
#[pyfunction]
#[pyo3(name = "_terminal_only_error_message_from")]
#[pyo3(signature = (terminal_tool, blocked_tool_name))]
fn terminal_only_error_message_py(
    terminal_tool: Option<String>,
    blocked_tool_name: &str,
) -> String {
    loop_decisions::terminal_only_error_message(terminal_tool.as_deref(), blocked_tool_name)
}

/// How many references an un-submitted terminal call cites.
#[pyfunction]
#[pyo3(name = "_count_terminal_answer_cited_refs")]
fn count_terminal_answer_cited_refs_py(tool_call: Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(loop_decisions::count_terminal_answer_cited_refs(
        &arguments_of(&tool_call)?,
    ))
}

/// Whether these matchers could match a payload naming this tool.
#[pyfunction]
#[pyo3(name = "_hook_matchers_could_match_tool")]
fn hook_matchers_could_match_tool_py(
    matchers: Bound<'_, PyAny>,
    tool_name: &str,
) -> PyResult<bool> {
    let read: IndexMap<String, Value> = match py_to_value(&matchers)? {
        Value::Object(map) => map.into_iter().collect(),
        _ => IndexMap::new(),
    };
    Ok(loop_decisions::hook_matchers_could_match_tool(&read, tool_name))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "query", "protocore._native.runtime.query")?;
    m.add("INTERNAL_ERROR_KIND", loop_decisions::INTERNAL_ERROR_KIND)?;
    m.add(
        "_PROVIDER_ADVANCE_REASONS",
        PyFrozenSet::new(m.py(), loop_decisions::PROVIDER_ADVANCE_REASONS)?,
    )?;
    m.add(
        "_WRITE_PATH_ARG_NAMES",
        PyTuple::new(m.py(), loop_decisions::WRITE_PATH_ARG_NAMES)?,
    )?;
    m.add(
        "_WRITE_PATH_KEYS",
        PyTuple::new(m.py(), loop_decisions::WRITE_PATH_KEYS)?,
    )?;
    m.add(
        "_TERMINAL_CANDIDATE_REVETO_FALLBACK",
        loop_decisions::TERMINAL_CANDIDATE_REVETO_FALLBACK,
    )?;
    m.add("_HELPERS_METADATA_KEY", loop_decisions::HELPERS_METADATA_KEY)?;
    m.add(
        "_TOOL_CALL_ID_METADATA_KEY",
        loop_decisions::TOOL_CALL_ID_METADATA_KEY,
    )?;
    m.add(
        "_RUNTIME_INTERNAL_METADATA_PREFIX",
        loop_decisions::RUNTIME_INTERNAL_METADATA_PREFIX,
    )?;
    m.add_function(wrap_pyfunction!(reason_permits_provider_advance_py, &m)?)?;
    m.add_function(wrap_pyfunction!(transient_retry_backoff_seconds_py, &m)?)?;
    m.add_function(wrap_pyfunction!(content_block_visibility_py, &m)?)?;
    m.add_function(wrap_pyfunction!(answer_narration_split_active_py, &m)?)?;
    m.add_function(wrap_pyfunction!(settled_narration_split_py, &m)?)?;
    m.add_function(wrap_pyfunction!(split_answer_text_blocks_py, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_call_continues_run_py, &m)?)?;
    m.add_function(wrap_pyfunction!(strip_tool_name_prefix_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_terminal_tool_name_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_non_terminal_tool_activity_py, &m)?)?;
    m.add_function(wrap_pyfunction!(safe_finalization_reason_suffix_py, &m)?)?;
    m.add_function(wrap_pyfunction!(
        tool_result_content_with_finalization_hint_py,
        &m
    )?)?;
    m.add_function(wrap_pyfunction!(parse_write_call_py, &m)?)?;
    m.add_function(wrap_pyfunction!(answer_names_file_py, &m)?)?;
    m.add_function(wrap_pyfunction!(truncated_call_state_path_py, &m)?)?;
    m.add_function(wrap_pyfunction!(truncated_call_path_py, &m)?)?;
    m.add_function(wrap_pyfunction!(truncated_call_paths_py, &m)?)?;
    m.add_function(wrap_pyfunction!(salvage_truncated_content_py, &m)?)?;
    m.add_function(wrap_pyfunction!(lowered_header_budget_py, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_candidate_message_py, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_candidate_hash_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_runtime_internal_metadata_key_py, &m)?)?;
    m.add_function(wrap_pyfunction!(circuit_breaker_corrective_text_py, &m)?)?;
    m.add_function(wrap_pyfunction!(prepend_system_sections_py, &m)?)?;
    m.add_function(wrap_pyfunction!(repair_outbound_tool_pairing_py, &m)?)?;
    m.add_function(wrap_pyfunction!(normalize_outbound_system_messages_py, &m)?)?;
    m.add_function(wrap_pyfunction!(synthesize_missing_tool_results_py, &m)?)?;
    m.add_function(wrap_pyfunction!(triggered_command_names_py, &m)?)?;
    m.add_function(wrap_pyfunction!(run_has_final_answer_py, &m)?)?;
    m.add_function(wrap_pyfunction!(has_visible_assistant_prose_after_work_py, &m)?)?;
    m.add_function(wrap_pyfunction!(visible_answer_after_work_py, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_name_for_call_id_py, &m)?)?;
    m.add_function(wrap_pyfunction!(history_has_tool_result_py, &m)?)?;
    m.add_function(wrap_pyfunction!(history_has_terminal_tool_result_py, &m)?)?;
    m.add_function(wrap_pyfunction!(history_tool_result_is_terminal_py, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_only_error_message_py, &m)?)?;
    m.add_function(wrap_pyfunction!(count_terminal_answer_cited_refs_py, &m)?)?;
    m.add_function(wrap_pyfunction!(hook_matchers_could_match_tool_py, &m)?)?;
    m.add(
        "_TERMINAL_ANSWER_REFS_KEY",
        loop_decisions::TERMINAL_ANSWER_REFS_KEY,
    )?;
    m.add(
        "_TERMINAL_ANSWER_REFS_LEGACY_ALIAS",
        loop_decisions::TERMINAL_ANSWER_REFS_LEGACY_ALIAS,
    )?;
    Ok(())
}
