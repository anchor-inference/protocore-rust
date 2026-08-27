// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bindings for the turn loop's own decisions.
//!
//! Only the decisions are here so far. The orchestration around them — the
//! stream, the dispatch rounds, the recovery paths — is still the reference's,
//! so this module is not yet the whole of what a facade would need to
//! re-export.

use std::collections::HashSet;

use indexmap::IndexMap;
use pyo3::exceptions::{PyRuntimeError, PyStopAsyncIteration, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyString, PyTuple};
use serde_json::{Map, Value};

use protocore::contracts::llm::{ProviderDelta, ProviderDeltaKind};
use protocore::contracts::runtime_constants::RuntimeConstants;
use protocore::contracts::types::{
    BlockVisibility, ContentBlock, Message, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY,
    SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE, SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY, SYNTHETIC_RECOVERY_CIRCUIT_BREAKER,
    SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL, SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
    SYNTHETIC_RECOVERY_LONGFILE_CONTINUE, SYNTHETIC_RECOVERY_LONGFILE_SALVAGE,
    SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL, SYNTHETIC_RECOVERY_TERMINAL_REPAIR,
    SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY, SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE,
    TERMINAL_TOOL_METADATA_KEY,
    TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY,
};
use protocore::contracts::types::utc_now;
use protocore::runtime::events::{EventType, TurnEvent};
use protocore::runtime::llm::delta_bridge;
use protocore::runtime::query as loop_decisions;
use protocore::contracts::tool_chunking::CHUNKABLE_CONTENT_MUTATION_ALLOWLIST;
use protocore::runtime::query::TERMINAL_TOOL_ANSWER_ARG_NAMES;
use protocore::contracts::tools::{
    SUBAGENT_DISPATCH_GROUP_METADATA_KEY, SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    SUBAGENT_TREE_PERMIT_METADATA_KEY,
};
use protocore::runtime::tool_dispatch::{
    DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY, DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY,
    DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY, DISPATCH_STRUCTURED_ERROR_METADATA_KEY, HELPER_SUBAGENT_TREE_BUDGET_KEY,
    HELPER_SUBAGENT_TREE_PERMIT_KEY, STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY,
    STRUCTURED_ERROR_REASON_KEY,
};
use protocore::contracts::skills::SkillIndexEntry;
use protocore::runtime::context::{budgets, manager};
use protocore::runtime::{
    compact_checkpoint, loop_guard, result_eviction, skill_index, tool_result_split,
};

use crate::compat::{
    facade_member, json_to_py, py_to_value, read_model, register_submodule, wrap_model,
};
use crate::coroutine::{NativeAsyncGenerator, NativeCoroutine, Settled, Shared, await_py, emit, shared};
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::types::{message_from_py, message_to_py};
use crate::runtime::context::compaction::messages_from_py;
use crate::runtime::events::envelope::turn_event_to_py;
use crate::runtime::compact_checkpoint::PyCompactCheckpoint;

/// The logger name the reference's own diagnostics carry.
const LOGGER_NAME: &str = "protocore.runtime.query";

pyo3::create_exception!(
    query,
    HelperStateTooDeep,
    PyRuntimeError,
    "Raised when a helper-bag value nests deeper than the copier will walk.\n\n\
     The bag holds tool-supplied state — a tool decides what it writes there \
     and the model decides what the tool is called with — so its depth is not \
     a property this module controls. Naming the condition keeps it out of the \
     generic recursion failure, which reaches the loop with no attribution."
);

/// Write one already-formatted diagnostic through the host's own logging.
fn warn(py: Python<'_>, message: &str) -> PyResult<()> {
    py.import("protocore.logging_utils")?
        .call_method1("get_logger", (LOGGER_NAME,))?
        .call_method1("warning", (message,))?;
    Ok(())
}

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

// ---------------------------------------------------------------------------
// reading the engine
// ---------------------------------------------------------------------------
//
// Everything below reads the engine through its attributes rather than off the
// native class, so a focused fixture standing in for one works the way the
// reference lets it.

fn cfg<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    engine.getattr("config")
}

fn rc_of<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    cfg(engine)?.getattr("rc")
}

fn rc_snapshot(engine: &Bound<'_, PyAny>) -> PyResult<RuntimeConstants> {
    snapshot_from_py(&rc_of(engine)?)
}

fn run_id_of(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    cfg(engine)?.getattr("run_id")?.extract()
}

fn turn_id_of(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    engine.call_method0("turn_id")?.extract()
}

fn expected_terminal_tool(engine: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    Ok(cfg(engine)?
        .getattr("expected_terminal_tool")?
        .extract::<Option<String>>()?
        .filter(|name| !name.is_empty()))
}

fn state_value(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    let state = engine.getattr("state")?;
    match state.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => Ok(text),
        Err(_) => state.str()?.extract(),
    }
}

fn history_messages(engine: &Bound<'_, PyAny>) -> PyResult<Vec<Message>> {
    messages_from_py(&engine.getattr("history")?)
}

/// The per-run helper bag, when it is the mutable mapping a host composed.
fn helper_bag<'py>(engine: &Bound<'py, PyAny>) -> Option<Bound<'py, PyDict>> {
    engine
        .getattr("_helpers")
        .ok()
        .and_then(|value| value.cast_into::<PyDict>().ok())
}

/// Build one envelope with the run's id already on it.
fn event(
    py: Python<'_>,
    kind: EventType,
    run_id: &str,
    payload: Map<String, Value>,
) -> PyResult<Py<PyAny>> {
    turn_event_to_py(py, TurnEvent::new(kind, run_id, payload))
}

/// A payload built from pairs, in the order the reference writes them.
fn payload(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

/// The value of a phase, whichever spelling the caller holds it as.
fn loop_state(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    facade_member(py, "protocore.runtime.loop_state", "LoopState", name)
}

// ---------------------------------------------------------------------------
// the wind-down
// ---------------------------------------------------------------------------

/// Begin the run wind-down for `cause`. The ONE entry point.
///
/// Returns the events the caller must forward, or none when the wind-down does
/// not apply — it is off, or it is already running. Nothing is the caller's
/// signal to take its own terminal path, which is exactly what a second bound
/// reached DURING the wind-down should do: the run was already told to stop and
/// is now out of the turns it was given to do it.
///
/// Every bound routes here. Before, each ended somewhere different: one
/// appended a paragraph of advice to a tool result and let the agent keep
/// working, one nudged then forged an answer, one granted a best-effort turn,
/// one just stopped. What the caller does after this returns is mechanical and
/// the same everywhere: grant the wind-down its turns, persist, rebuild the
/// context so the next stream sees the narrowed surface, and continue.
#[pyfunction]
#[pyo3(name = "_enter_soft_stop")]
#[pyo3(signature = (engine, *, cause))]
fn enter_soft_stop(py: Python<'_>, engine: Bound<'_, PyAny>, cause: &str) -> PyResult<Py<PyAny>> {
    let soft_stop = py.import("protocore.runtime.soft_stop")?;
    let out = PyList::empty(py);
    if !soft_stop
        .call_method1("is_enabled", (&engine,))?
        .is_truthy()?
    {
        return Ok(out.into_any().unbind());
    }
    if soft_stop.call_method1("is_armed", (&engine,))?.is_truthy()? {
        return Ok(out.into_any().unbind());
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("cause_name", cause)?;
    let events = soft_stop.call_method("enter", (&engine,), Some(&kwargs))?;
    for item in events.try_iter()? {
        out.append(item?)?;
    }
    if !out.is_empty() {
        // The terminal-only guard shares this latch with the voluntary-finish
        // contract repair: it is what makes a blocked non-terminal dispatch
        // answer with an instruction to finalise rather than a bare denial.
        engine.setattr("_terminal_only_active", true)?;
    }
    Ok(out.into_any().unbind())
}

/// Turns the wind-down gets, counted from where the run actually is.
#[pyfunction]
#[pyo3(name = "_soft_stop_turn_budget")]
fn soft_stop_turn_budget(engine: Bound<'_, PyAny>, assistant_message_idx: i64) -> PyResult<i64> {
    Ok(assistant_message_idx + rc_snapshot(&engine)?.soft_stop_max_turns)
}

/// Whether this run has dispatched its whole cumulative tool-call budget.
///
/// Counted off the ledger's ordinal, which advances once per dispatched call in
/// transcript order on both the serial and the parallel path, and is persisted
/// — so a run re-driven on another host does not get a fresh budget. A leader
/// and each subagent run in separate engines with separate ledgers, so a
/// subagent's own calls are its own.
#[pyfunction]
#[pyo3(name = "_tool_call_budget_reached")]
fn tool_call_budget_reached(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let rc = rc_snapshot(&engine)?;
    let delegated = !cfg(&engine)?.getattr("parent_run_id")?.is_none();
    let cap = if delegated {
        rc.subagent_tool_call_soft_cap
    } else {
        rc.leader_tool_call_soft_cap
    };
    if cap <= 0 {
        return Ok(false);
    }
    let seq: i64 = engine.getattr("_tool_call_ledger_seq")?.extract()?;
    Ok(seq >= cap)
}

// ---------------------------------------------------------------------------
// the envelopes a turn emits about itself
// ---------------------------------------------------------------------------

/// Build one phase-change envelope.
///
/// The caller passes both ends explicitly, so the payload is accurate however
/// the transition is ordered against the emission. Reading the engine's own
/// phase here would make the "from" self-referential once the transition had
/// already been applied.
#[pyfunction]
#[pyo3(name = "_emit_state_change")]
#[pyo3(signature = (engine, from_state, to_state, *, reason))]
fn emit_state_change(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    from_state: Bound<'_, PyAny>,
    to_state: Bound<'_, PyAny>,
    reason: &str,
) -> PyResult<Py<PyAny>> {
    let read = |value: &Bound<'_, PyAny>| -> PyResult<String> {
        match value.getattr("value").and_then(|v| v.extract::<String>()) {
            Ok(text) => Ok(text),
            Err(_) => value.str()?.extract(),
        }
    };
    event(
        py,
        EventType::StateChanged,
        &run_id_of(&engine)?,
        payload(vec![
            ("from", Value::from(read(&from_state)?)),
            ("to", Value::from(read(&to_state)?)),
            ("reason", Value::from(reason)),
        ]),
    )
}

/// The one settle envelope a run emits, if it has not emitted one yet.
#[pyfunction]
#[pyo3(name = "_maybe_run_settled_event")]
fn maybe_run_settled_event(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    if !rc_snapshot(&engine)?.run_settled_enabled
        || engine.getattr("_run_settled_emitted")?.is_truthy()?
    {
        return Ok(py.None());
    }
    let phase = state_value(&engine)?;
    if phase == "compacting" {
        return Ok(py.None());
    }
    engine.setattr("_run_settled_emitted", true)?;
    let ledger = py_to_value(&engine.getattr("tool_call_ledger")?)?;
    event(
        py,
        EventType::RunSettled,
        &run_id_of(&engine)?,
        payload(vec![
            ("turn_id", Value::from(turn_id_of(&engine)?)),
            ("phase_was", Value::from(phase)),
            ("will_continue", Value::Bool(false)),
            // The two facts about the run neither the status nor the stop
            // reason carries: was the reader answered, and what did the run
            // actually call. Both ride the settle event because it fires once
            // per run, unlike the stop envelope, which fires per round.
            (
                "has_final_answer",
                Value::Bool(engine.getattr("has_final_answer")?.is_truthy()?),
            ),
            ("tool_calls", ledger),
            (
                "tool_calls_truncated",
                Value::Bool(engine.getattr("tool_call_ledger_truncated")?.is_truthy()?),
            ),
        ]),
    )
}

/// The token block a stop envelope carries.
///
/// Includes the cache split, so a reader downstream can compute a hit rate
/// without going back to the run's own state for it.
#[pyfunction]
#[pyo3(name = "_tokens_used_payload")]
fn tokens_used_payload(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let usage = engine.getattr("total_usage")?;
    let out = PyDict::new(py);
    out.set_item("input", usage.getattr("this_turn_input")?)?;
    out.set_item("output", usage.getattr("this_turn_output")?)?;
    out.set_item("total", usage.call_method0("this_turn_total")?)?;
    out.set_item("cache_read", usage.getattr("this_turn_cache_read")?)?;
    out.set_item("cache_creation", usage.getattr("this_turn_cache_creation")?)?;
    Ok(out.into_any().unbind())
}

/// The observability envelope one provider call carries.
#[pyfunction]
#[pyo3(name = "_observability_context")]
#[pyo3(signature = (engine, *, call_purpose, call_category))]
fn observability_context(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    call_purpose: &str,
    call_category: &str,
) -> PyResult<Py<PyAny>> {
    let config = cfg(&engine)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("tenant_id", config.getattr("tenant_id")?)?;
    kwargs.set_item("run_id", config.getattr("run_id")?)?;
    kwargs.set_item("parent_run_id", config.getattr("parent_run_id")?)?;
    kwargs.set_item("session_id", config.getattr("session_id")?)?;
    kwargs.set_item("agent_id", config.getattr("subagent_id")?)?;
    kwargs.set_item("call_purpose", call_purpose)?;
    kwargs.set_item("call_category", call_category)?;
    Ok(py
        .import("protocore.contracts.llm")?
        .getattr("LLMObservabilityContext")?
        .call((), Some(&kwargs))?
        .unbind())
}

/// Which category of call this engine's own provider calls belong to.
#[pyfunction]
#[pyo3(name = "_provider_call_category")]
fn provider_call_category(engine: Bound<'_, PyAny>) -> PyResult<&'static str> {
    if cfg(&engine)?.getattr("parent_run_id")?.is_none() {
        return Ok("agent_call");
    }
    Ok("subagent_call")
}

/// Pin a result the call asked to keep.
#[pyfunction]
#[pyo3(name = "_pin_keep_flag")]
fn pin_keep_flag(engine: Bound<'_, PyAny>, tool_call: Bound<'_, PyAny>) -> PyResult<()> {
    let arguments = tool_call.getattr("arguments")?;
    if let Value::Object(map) = py_to_value(&arguments)?
        && map.get("keep") == Some(&Value::Bool(true))
    {
        engine.call_method1("pin_tool_result", (tool_call.getattr("id")?,))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// the terminal tool
// ---------------------------------------------------------------------------

/// The terminal tool this engine declares, if it declares one.
#[pyfunction]
#[pyo3(name = "_resolved_terminal_tool_name")]
fn resolved_terminal_tool_name(engine: Bound<'_, PyAny>) -> PyResult<Option<String>> {
    expected_terminal_tool(&engine)
}

/// Whether a non-terminal dispatch must now be refused.
///
/// Armed by the wind-down and by nothing else. The narrowed surface already
/// means a withdrawn tool is neither advertised nor admitted, so this is not
/// what stops the call — it is what the model reads when it tries one anyway,
/// off a stale schema in its own context.
#[pyfunction]
#[pyo3(name = "_terminal_only_enforced")]
fn terminal_only_enforced(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<bool> {
    py.import("protocore.runtime.soft_stop")?
        .call_method1("tools_withdrawn", (&engine,))?
        .is_truthy()
}

/// Whether this call is refused because the run is finalising.
///
/// True only when the wind-down has withdrawn the tools, the latch the turn
/// flipped is set, a terminal tool actually resolves — with none there is
/// nothing to force, so the guard never blocks — no successful terminal result
/// is in the transcript yet, and the call is not that terminal tool.
#[pyfunction]
#[pyo3(name = "_terminal_only_blocks")]
fn terminal_only_blocks(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<bool> {
    if !terminal_only_enforced(py, engine.clone())? {
        return Ok(false);
    }
    if !engine
        .getattr("_terminal_only_active")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false)
    {
        return Ok(false);
    }
    let expected = expected_terminal_tool(&engine)?;
    if loop_decisions::history_has_terminal_tool_result(
        &history_messages(&engine)?,
        expected.as_deref(),
    ) {
        return Ok(false);
    }
    let Some(terminal_tool_name) = expected else {
        return Ok(false);
    };
    let name: String = tool_call.getattr("name")?.extract()?;
    Ok(name != terminal_tool_name)
}

/// Whether THIS run has a successful terminal tool result.
#[pyfunction]
#[pyo3(name = "_history_has_terminal_tool_result")]
fn history_has_terminal_tool_result(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(loop_decisions::history_has_terminal_tool_result(
        &history_messages(&engine)?,
        expected_terminal_tool(&engine)?.as_deref(),
    ))
}

/// Whether the result just appended for this call is a terminal one.
#[pyfunction]
#[pyo3(name = "_history_tool_result_is_terminal")]
fn history_tool_result_is_terminal(
    engine: Bound<'_, PyAny>,
    tool_call_id: &str,
) -> PyResult<bool> {
    Ok(loop_decisions::history_tool_result_is_terminal(
        &history_messages(&engine)?,
        tool_call_id,
        expected_terminal_tool(&engine)?.as_deref(),
    ))
}

/// Whether the run needs the contract-repair nudge toward its terminal tool.
#[pyfunction]
#[pyo3(name = "_terminal_tool_nudge_required")]
fn terminal_tool_nudge_required(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    if history_has_terminal_tool_result(engine.clone())? {
        return Ok(false);
    }
    Ok(expected_terminal_tool(&engine)?.is_some() && rc_snapshot(&engine)?.terminal_tool_nudge_enabled)
}

/// Whether a successful outcome explicitly ends the loop.
///
/// The parallel-dispatch counterpart of the transcript question, with the same
/// guard: where a terminal tool is declared, a flagged success counts only when
/// the call's name matches it.
#[pyfunction]
#[pyo3(name = "_dispatch_outcome_is_terminal")]
#[pyo3(signature = (outcome, *, engine, tool_name))]
fn dispatch_outcome_is_terminal(
    outcome: Bound<'_, PyAny>,
    engine: Bound<'_, PyAny>,
    tool_name: &str,
) -> PyResult<bool> {
    if outcome.is_none()
        || !outcome.getattr("success")?.is_truthy()?
        || outcome.getattr("is_error")?.is_truthy()?
    {
        return Ok(false);
    }
    let metadata = outcome.getattr("metadata")?;
    let flagged = match py_to_value(&metadata)? {
        Value::Object(map) => map.get(TERMINAL_TOOL_METADATA_KEY) == Some(&Value::Bool(true)),
        _ => false,
    };
    if !flagged {
        return Ok(false);
    }
    let Some(expected) = expected_terminal_tool(&engine)? else {
        return Ok(true);
    };
    Ok(tool_name == expected)
}

/// Whether THIS run landed a successful write.
///
/// The tools that count come from the constants, so no host tool name is
/// hardcoded. Scoped to this run: a follow-up run inherits an earlier one's
/// write through history seeding, and over the whole transcript that write
/// would drop the write-first steer from the nudge for exactly the run that
/// has produced nothing.
#[pyfunction]
#[pyo3(name = "_history_has_file_write_result")]
fn history_has_file_write_result(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let rc = rc_snapshot(&engine)?;
    let write_names: HashSet<&str> = rc
        .terminal_tool_nudge_file_write_tool_names
        .iter()
        .map(String::as_str)
        .collect();
    if write_names.is_empty() {
        return Ok(false);
    }
    let history = history_messages(&engine)?;
    for message in history.iter().filter(|m| loop_decisions::is_this_run_message(m)) {
        for block in &message.content_blocks {
            let ContentBlock::ToolResult {
                tool_call_id,
                is_error,
                ..
            } = block
            else {
                continue;
            };
            if *is_error {
                continue;
            }
            if let Some(name) = loop_decisions::tool_name_for_call_id(&history, tool_call_id)
                && write_names.contains(name.as_str())
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether this run called at least one non-terminal tool.
///
/// The answer floor is a length test, and a length test cannot by itself tell
/// a reply that collapsed from one that is correctly brief. What separates
/// them is whether there was anything to report: a run that searched,
/// delegated or wrote files and then answered in a few dozen characters has
/// under-reported its own work, while a run that answered a greeting without
/// touching a tool has reported everything it had.
#[pyfunction]
#[pyo3(name = "_run_did_non_terminal_work")]
fn run_did_non_terminal_work(engine: Bound<'_, PyAny>, terminal_tool: &str) -> PyResult<bool> {
    let history = history_messages(&engine)?;
    Ok(history
        .iter()
        .filter(|m| loop_decisions::is_this_run_message(m))
        .any(|message| {
            message
                .content_blocks
                .iter()
                .any(|block| loop_decisions::is_non_terminal_tool_activity(block, terminal_tool))
        }))
}

/// Whether the last turn is the prose-gate repair the dispatch just appended.
///
/// Lets the serial loop see a prose-gate refusal without a transient flag: the
/// refusal appends a non-terminal error result plus a synthetic user turn
/// tagged as that repair. When that is the tail, the loop stops the batch
/// rather than dispatching a later sibling after the repair turn.
#[pyfunction]
#[pyo3(name = "_prose_gate_just_injected")]
fn prose_gate_just_injected(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let history = history_messages(&engine)?;
    let Some(last) = history.last() else {
        return Ok(false);
    };
    Ok(last.role == MessageRole::User
        && last.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
            == Some(&Value::from(SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR)))
}

/// Whether the run's wall-clock budget is nearly spent.
///
/// Measured from where the run started, and fired early enough that a final
/// terminal round-trip can still complete before anything outside kills the
/// run. No budget, or a clock never stamped, means no deadline. A negative
/// start is valid after a resume, where the persisted elapsed time exceeds the
/// new process's own uptime.
#[pyfunction]
#[pyo3(name = "_terminal_deadline_reached")]
fn terminal_deadline_reached(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let rc = rc_snapshot(&engine)?;
    if rc.agent_max_seconds <= 0.0 {
        return Ok(false);
    }
    let started: f64 = engine
        .getattr("_run_started_monotonic")
        .ok()
        .and_then(|value| value.extract().ok())
        .unwrap_or(0.0);
    if started == 0.0 {
        return Ok(false);
    }
    // Floored at zero, so a slack at or beyond the budget still finalises
    // promptly rather than going negative.
    let threshold = (rc.agent_max_seconds - rc.agent_deadline_finalize_slack_seconds).max(0.0);
    let now: f64 = py
        .import("time")?
        .call_method0("monotonic")?
        .extract()?;
    Ok((now - started) >= threshold)
}

/// The consecutive-error cap the breaker trips on.
///
/// A corrupted or absent value degrades to the declared default, so the
/// breaker can never trip on the very first error; a value below two would
/// mean exactly that, so it is clamped out.
#[pyfunction]
#[pyo3(name = "_resolve_max_consecutive_tool_errors")]
fn resolve_max_consecutive_tool_errors(engine: Bound<'_, PyAny>) -> PyResult<i64> {
    let raw = rc_of(&engine)?
        .getattr("max_consecutive_tool_errors")
        .ok()
        .and_then(|value| value.extract::<i64>().ok());
    Ok(match raw {
        Some(value) if value >= 2 => value,
        _ => 3,
    })
}

/// The current safety band, or nothing at all.
///
/// Zero when the band is off, when nothing wired one into the bag, or when
/// reading it raises — the record-keeping plane must never block a call.
#[pyfunction]
#[pyo3(name = "_resolve_safety_band_value")]
fn resolve_safety_band_value(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<i64> {
    if !rc_of(&engine)?
        .getattr("adaptive_safety_band_enabled")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false)
    {
        return Ok(0);
    }
    let Some(bag) = helper_bag(&engine) else {
        return Ok(0);
    };
    let Some(band) = bag.get_item("adaptive_safety_band")? else {
        return Ok(0);
    };
    if band.is_none() {
        return Ok(0);
    }
    let current = band
        .call_method0("current")
        .and_then(|value| value.extract::<i64>());
    match current {
        Ok(value) => Ok(std::cmp::max(0, value)),
        Err(_) => {
            warn(
                py,
                "adaptive_safety_band.current() raised — assuming band=0",
            )?;
            Ok(0)
        }
    }
}

// ---------------------------------------------------------------------------
// the history the next request is built from
// ---------------------------------------------------------------------------

/// The view of the transcript the next request sees.
///
/// Eviction never touches what is stored: the read-shaped results are replaced
/// only here, a compaction checkpoint clips the view to its retained tail, and
/// a result too large for the model is split so the body it reads is bounded
/// while the whole of it travels beside it. Returns the view and the ids whose
/// content went.
#[pyfunction]
#[pyo3(name = "_llm_history")]
fn llm_history(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let originals: Vec<Py<PyAny>> = engine
        .getattr("history")?
        .try_iter()?
        .map(|item| item.map(Bound::unbind))
        .collect::<PyResult<Vec<_>>>()?;
    let read: Vec<Message> = originals
        .iter()
        .map(|item| message_from_py(item.bind(py)))
        .collect::<PyResult<Vec<_>>>()?;
    let rc = rc_snapshot(&engine)?;

    let mut pinned: HashSet<String> = HashSet::new();
    for item in engine.getattr("_pinned_tool_result_ids")?.try_iter()? {
        pinned.insert(item?.extract()?);
    }
    let (mut view, evicted) = result_eviction::evict_history_for_llm(&read, &rc, &pinned);

    let checkpoint = engine
        .getattr("compact_checkpoint")
        .ok()
        .and_then(|held| held.cast_into::<PyCompactCheckpoint>().ok())
        .map(|held| held.get().read());
    view = compact_checkpoint::apply_checkpoint(&view, checkpoint.as_ref());

    if rc.tool_result_split_enabled {
        for message in view.iter_mut() {
            let mut changed = false;
            let mut blocks: Vec<ContentBlock> = Vec::with_capacity(message.content_blocks.len());
            for block in &message.content_blocks {
                let ContentBlock::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                    metadata,
                } = block
                else {
                    blocks.push(block.clone());
                    continue;
                };
                let (body, details) = tool_result_split::split_result(content, &rc, None);
                if &body == content {
                    blocks.push(block.clone());
                    continue;
                }
                let mut carried = metadata.clone();
                if let Some(details) = details {
                    carried.insert(
                        "ui_details".to_string(),
                        Value::Object(details.into_iter().collect()),
                    );
                }
                blocks.push(ContentBlock::ToolResult {
                    tool_call_id: tool_call_id.clone(),
                    content: body,
                    is_error: *is_error,
                    metadata: carried,
                });
                changed = true;
            }
            if changed {
                message.content_blocks = blocks;
            }
        }
    }

    // A message no pass touched is handed back as the caller's own object, so
    // a prompt built twice from an unchanged transcript is byte-identical.
    let out = PyList::empty(py);
    let mut spent: Vec<bool> = vec![false; read.len()];
    for message in view {
        let mut reused = false;
        for (index, original) in read.iter().enumerate() {
            if !spent[index] && original == &message {
                out.append(originals[index].bind(py))?;
                spent[index] = true;
                reused = true;
                break;
            }
        }
        if !reused {
            out.append(message_to_py(py, message)?)?;
        }
    }
    let ids = PyList::new(py, evicted)?;
    Ok((out, ids).into_pyobject(py)?.unbind().into_any())
}

/// Put held-back text on the wire, through the ordinary delta mapping.
///
/// The buffered head is released as one delta rather than replayed as the many
/// the provider sent. A reader appends deltas in order, so the rendered block
/// is identical; the only visible difference is that the first characters of a
/// split block arrive together instead of one token at a time.
#[pyfunction]
#[pyo3(name = "_text_delta_events")]
#[pyo3(signature = (engine, text, *, block_idx))]
fn text_delta_events(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    text: &str,
    block_idx: i64,
) -> PyResult<Py<PyAny>> {
    let delta = ProviderDelta {
        kind: ProviderDeltaKind::Text,
        content: Some(text.to_string()),
        ..ProviderDelta::default()
    };
    let out = PyList::empty(py);
    for envelope in delta_bridge::delta_to_turn_events(
        &delta,
        &run_id_of(&engine)?,
        &turn_id_of(&engine)?,
        block_idx,
    ) {
        out.append(turn_event_to_py(py, envelope)?)?;
    }
    Ok(out.into_any().call_method0("__iter__")?.unbind())
}

/// Cut a repeating tail out of a stream attempt, and say so.
#[pyfunction]
#[pyo3(name = "_apply_stream_loop_guard")]
fn apply_stream_loop_guard(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    stream_result: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let text_buffer: String = stream_result.getattr("text_buffer")?.extract()?;
    let reasoning_buffer: String = stream_result.getattr("reasoning_buffer")?.extract()?;
    let rc = rc_snapshot(&engine)?;
    let (new_text, new_reason, hit) =
        loop_guard::inspect_stream_repeat(&text_buffer, &reasoning_buffer, &rc);
    let Some(hit) = hit else {
        return Ok(py.None());
    };
    let fragments = |value: &str| -> PyResult<Bound<'_, PyList>> {
        if value.is_empty() {
            return Ok(PyList::empty(py));
        }
        PyList::new(py, [value])
    };
    stream_result.setattr("_text_fragments", fragments(&new_text)?)?;
    stream_result.setattr("_reasoning_fragments", fragments(&new_reason)?)?;
    let nudge: i64 = engine.getattr("_loop_guard_nudge_count")?.extract::<i64>()? + 1;
    engine.setattr("_loop_guard_nudge_count", nudge)?;
    event(
        py,
        EventType::LoopGuardFired,
        &run_id_of(&engine)?,
        payload(vec![
            ("kind", Value::from(hit.kind)),
            ("nudge_index", Value::from(nudge)),
            ("stripped_chars", Value::from(hit.stripped_chars)),
        ]),
    )
}

/// Split a batch into the calls that may run and the ones the guard refused.
///
/// A call whose fingerprint has already been executed as often as it may be is
/// answered with a failed result rather than run again, and the count advances
/// for every call either way — a refusal is still an attempt.
#[pyfunction]
#[pyo3(name = "_block_identical_tools")]
fn block_identical_tools(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_calls: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let rc = rc_snapshot(&engine)?;
    let run_id = run_id_of(&engine)?;
    let counts_obj = engine.getattr("_identical_tool_counts")?;
    let executable = PyList::empty(py);
    let events = PyList::empty(py);
    for call in tool_calls.try_iter()? {
        let call = call?;
        let name: String = call.getattr("name")?.extract()?;
        let arguments = py_to_value(&call.getattr("arguments")?)?;
        let fingerprint = loop_guard::canonical_tool_fingerprint(&name, &arguments);
        let mut counts: IndexMap<String, i64> = IndexMap::new();
        for (key, value) in counts_obj.cast::<PyDict>()?.iter() {
            counts.insert(key.extract()?, value.extract()?);
        }
        let blocked = loop_guard::identical_tool_should_block(&fingerprint, &counts, &rc);
        let seen = counts.get(&fingerprint).copied().unwrap_or(0);
        counts_obj.set_item(&fingerprint, seen + 1)?;
        if !blocked {
            executable.append(&call)?;
            continue;
        }
        let call_id: String = call.getattr("id")?.extract()?;
        let mut metadata: IndexMap<String, Value> = IndexMap::new();
        metadata.insert("loop_guard".to_string(), Value::from("identical_tool"));
        let refusal = Message {
            role: MessageRole::Tool,
            content_blocks: vec![ContentBlock::ToolResult {
                tool_call_id: call_id.clone(),
                content: "identical tool call blocked by loop guard; change arguments or stop repeating this call".to_string(),
                is_error: true,
                metadata,
            }],
            reasoning_content: None,
            created_at: utc_now(),
            metadata: IndexMap::new(),
        };
        engine
            .getattr("history")?
            .call_method1("append", (message_to_py(py, refusal)?,))?;
        events.append(event(
            py,
            EventType::ToolResult,
            &run_id,
            payload(vec![
                ("tool_call_id", Value::from(call_id.clone())),
                (
                    "content",
                    Value::from("identical tool call blocked by loop guard"),
                ),
                ("is_error", Value::Bool(true)),
            ]),
        )?)?;
        let nudge: i64 = engine.getattr("_loop_guard_nudge_count")?.extract()?;
        events.append(event(
            py,
            EventType::LoopGuardFired,
            &run_id,
            payload(vec![
                ("kind", Value::from("identical_tool")),
                ("nudge_index", Value::from(nudge)),
                ("tool_call_id", Value::from(call_id)),
                ("tool_name", Value::from(name)),
            ]),
        )?)?;
    }
    Ok((executable, events).into_pyobject(py)?.unbind().into_any())
}

/// The record of exactly which tools the provider was offered.
#[pyfunction]
#[pyo3(name = "_tool_surface_advertised_payload")]
fn tool_surface_advertised_payload(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    context: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let policy = engine.getattr("effective_tool_policy")?;
    let names_of = |value: Bound<'_, PyAny>| -> PyResult<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for item in value.try_iter()? {
            out.push(item?.extract()?);
        }
        Ok(out)
    };
    let toolsearch_pins: HashSet<String> = names_of(
        engine
            .getattr("context_manager")?
            .call_method0("pinned_tool_names")?,
    )?
    .into_iter()
    .collect();
    let forced_pins: HashSet<String> = names_of(policy.getattr("forced_pinned")?)?
        .into_iter()
        .collect();
    let configured_pins: HashSet<String> = names_of(policy.getattr("pinned")?)?
        .into_iter()
        .filter(|name| !toolsearch_pins.contains(name))
        .collect();

    let mut tool_names: Vec<String> = Vec::new();
    let tools = PyList::empty(py);
    for tool in context.getattr("tools")?.try_iter()? {
        let tool = tool?;
        let name: String = tool.getattr("name")?.extract()?;
        let mut sources: Vec<&str> = Vec::new();
        if toolsearch_pins.contains(&name) {
            sources.push("toolsearch_pin");
        }
        if configured_pins.contains(&name) {
            sources.push("configured_pin");
        }
        if forced_pins.contains(&name) {
            sources.push("forced_pin");
        }
        if sources.is_empty() {
            sources.push("retrieved_or_visible");
        }
        let entry = PyDict::new(py);
        entry.set_item("name", &name)?;
        entry.set_item("description", tool.getattr("description")?)?;
        entry.set_item("sources", PyList::new(py, sources)?)?;
        tools.append(entry)?;
        tool_names.push(name);
    }
    let sorted = |set: HashSet<String>| -> Vec<String> {
        let mut names: Vec<String> = set.into_iter().collect();
        names.sort();
        names
    };
    let out = PyDict::new(py);
    out.set_item("turn_id", turn_id_of(&engine)?)?;
    out.set_item("tool_count", tool_names.len())?;
    out.set_item("tool_names", PyList::new(py, &tool_names)?)?;
    out.set_item(
        "toolsearch_pinned_tool_names",
        PyList::new(py, sorted(toolsearch_pins))?,
    )?;
    out.set_item(
        "configured_pinned_tool_names",
        PyList::new(py, sorted(configured_pins))?,
    )?;
    out.set_item(
        "forced_pinned_tool_names",
        PyList::new(py, sorted(forced_pins))?,
    )?;
    out.set_item("retrieval_top_k", rc_snapshot(&engine)?.tool_retrieval_top_k)?;
    out.set_item("tools", tools)?;
    Ok(out.into_any().unbind())
}

// ---------------------------------------------------------------------------
// the instruction files a run activates
// ---------------------------------------------------------------------------

/// The project roots the host bound to this run, if it bound any.
#[pyfunction]
#[pyo3(name = "_rule_project_roots")]
fn rule_project_roots(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let mut out: Vec<String> = Vec::new();
    if let Ok(raw) = engine.getattr("rule_project_roots")
        && raw.is_truthy().unwrap_or(false)
    {
        for item in raw.try_iter()? {
            out.push(item?.str()?.extract()?);
        }
    }
    Ok(PyTuple::new(py, out)?.into_any().unbind())
}

/// The paths and bodies the host offered this run, if it offered any.
#[pyfunction]
#[pyo3(name = "_rule_file_tuples")]
fn rule_file_tuples(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let out = PyList::empty(py);
    let Ok(files) = engine.getattr("rule_files") else {
        return Ok(out.into_any().unbind());
    };
    if !files.is_truthy().unwrap_or(false) {
        return Ok(out.into_any().unbind());
    }
    for item in files.try_iter()? {
        let item = item?;
        let path: String = item.get_item(0)?.str()?.extract()?;
        let body: String = item.get_item(1)?.str()?.extract()?;
        out.append(PyTuple::new(py, [path, body])?)?;
    }
    Ok(out.into_any().unbind())
}

/// Activate the instruction files governing a path this call just touched.
#[pyfunction]
#[pyo3(name = "_activate_rules_from_tool")]
fn activate_rules_from_tool(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<()> {
    let name: String = tool_call.getattr("name")?.extract()?;
    if !matches!(name.as_str(), "Read" | "Write" | "Edit" | "Glob" | "Grep") {
        return Ok(());
    }
    let arguments = py_to_value(&tool_call.getattr("arguments")?)?;
    let Value::Object(args) = arguments else {
        return Ok(());
    };
    let path = ["path", "file_path", "pattern"]
        .iter()
        .find_map(|key| match args.get(*key) {
            Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default();
    if path.is_empty() {
        return Ok(());
    }
    let rules = py.import("protocore.runtime.rules_activation")?;
    let discovered = engine.getattr("discovered_rules")?;
    if rc_snapshot(&engine)?.rules_discovery_enabled && !discovered.is_truthy()? {
        let files = rule_file_tuples(py, engine.clone())?;
        if files.bind(py).is_truthy()? {
            let kwargs = PyDict::new(py);
            kwargs.set_item("project_roots", rule_project_roots(py, engine.clone())?)?;
            let found = rules.call_method(
                "discover_agents_md",
                (files, rc_of(&engine)?),
                Some(&kwargs),
            )?;
            engine.setattr("discovered_rules", found)?;
        }
    }
    let before: Vec<String> = engine.getattr("active_rule_paths")?.extract()?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("touched_path", &path)?;
    kwargs.set_item("tool_name", &name)?;
    kwargs.set_item(
        "discovered",
        PyList::new(
            py,
            engine
                .getattr("discovered_rules")?
                .try_iter()?
                .collect::<PyResult<Vec<_>>>()?,
        )?,
    )?;
    kwargs.set_item("already_active", PyList::new(py, &before)?)?;
    kwargs.set_item("rc", rc_of(&engine)?)?;
    let active = rules.call_method("activate_on_filesystem_touch", (), Some(&kwargs))?;
    engine.setattr("active_rule_paths", &active)?;
    let after: Vec<String> = active.extract()?;
    if after != before {
        let fresh: Vec<&String> = after.iter().filter(|path| !before.contains(path)).collect();
        engine.setattr("_pending_rules_activated", PyList::new(py, fresh)?)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// the live controls a run reads mid-flight
// ---------------------------------------------------------------------------

/// Place one queue's prompts into the transcript, and say what is left.
#[pyfunction]
#[pyo3(name = "_inject_queue_into_history")]
#[pyo3(signature = (engine, *, kind, raw_queue, mode))]
fn inject_queue_into_history(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    kind: &str,
    raw_queue: Bound<'_, PyAny>,
    mode: &str,
) -> PyResult<Py<PyAny>> {
    if !rc_snapshot(&engine)?.steer_follow_up_enabled || !raw_queue.is_truthy()? {
        return Ok(py.None());
    }
    let live = py.import("protocore.runtime.live_control")?;
    let queued = live.getattr("QueuedPrompt")?;
    let items = PyList::empty(py);
    for raw in raw_queue.try_iter()? {
        items.append(queued.call_method1("from_dict", (raw?,))?)?;
    }
    let placed_and_rest = live.call_method1("place_items", (&items, mode))?;
    let placed = placed_and_rest.get_item(0)?;
    let remaining = placed_and_rest.get_item(1)?;
    let message = live.call_method1("placed_as_user_message", (&placed,))?;
    if message.is_none() {
        return Ok(py.None());
    }
    engine.getattr("history")?.call_method1("append", (&message,))?;
    let remaining_dicts = PyList::empty(py);
    for item in remaining.try_iter()? {
        remaining_dicts.append(item?.call_method0("to_dict")?)?;
    }
    engine.setattr(
        if kind == "steer" {
            "_steer_queue"
        } else {
            "_follow_up_queue"
        },
        &remaining_dicts,
    )?;
    let mut ids: Vec<Value> = Vec::new();
    for item in placed.try_iter()? {
        ids.push(Value::from(item?.getattr("id")?.extract::<String>()?));
    }
    let left = remaining_dicts.len() as i64;
    event(
        py,
        EventType::QueueUpdate,
        &run_id_of(&engine)?,
        payload(vec![
            ("placed", Value::Array(ids)),
            ("kind", Value::from(kind)),
            ("remaining", Value::from(left)),
        ]),
    )
}

/// Place the steering prompts a caller queued mid-run.
#[pyfunction]
#[pyo3(name = "_inject_steer_into_history")]
fn inject_steer_into_history(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let queue = engine.getattr("_steer_queue")?;
    let mode = rc_snapshot(&engine)?.steer_default_mode;
    inject_queue_into_history(py, engine, "steer", queue, &mode)
}

/// Place the follow-up prompts a caller queued mid-run.
#[pyfunction]
#[pyo3(name = "_inject_follow_up_into_history")]
fn inject_follow_up_into_history(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let queue = engine.getattr("_follow_up_queue")?;
    let mode = rc_snapshot(&engine)?.follow_up_default_mode;
    inject_queue_into_history(py, engine, "follow_up", queue, &mode)
}

// ---------------------------------------------------------------------------
// which calls may run beside each other
// ---------------------------------------------------------------------------

/// The required fields and opt-in flag a registered tool declares.
///
/// Nothing when the tool is unknown or its schema cannot be read, which the
/// shared predicate then treats as not-content and the caller answers with the
/// generic resume.
#[pyfunction]
#[pyo3(name = "_tool_content_schema")]
fn tool_content_schema(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_name: &str,
) -> PyResult<Py<PyAny>> {
    let empty = |py: Python<'_>| -> PyResult<Py<PyAny>> {
        Ok((PyList::empty(py), py.None())
            .into_pyobject(py)?
            .unbind()
            .into_any())
    };
    if tool_name.is_empty() {
        return empty(py);
    }
    let tool = engine.getattr("tools")?.call_method1("get", (tool_name,))?;
    if tool.is_none() {
        return empty(py);
    }
    let Ok(params) = tool
        .getattr("definition")
        .and_then(|definition| definition.getattr("parameters"))
    else {
        return empty(py);
    };
    let required = match params.getattr("required") {
        Ok(value) if value.is_truthy().unwrap_or(false) => {
            PyList::new(py, value.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
        }
        _ => PyList::empty(py),
    };
    let flag = params
        .getattr("chunkable_content_mutation")
        .ok()
        .and_then(|value| value.extract::<Option<bool>>().ok().flatten());
    Ok((required, flag).into_pyobject(py)?.unbind().into_any())
}

/// Whether a truncated call is a chunkable file-content mutation.
#[pyfunction]
#[pyo3(name = "_is_content_mutation_truncation")]
fn is_content_mutation_truncation(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<bool> {
    let args = arguments_of(&tool_call)?;
    if args.contains_key("content") {
        return Ok(false);
    }
    let name: String = tool_call.getattr("name")?.extract()?;
    let schema = tool_content_schema(py, engine, &name)?;
    let schema = schema.bind(py);
    let required: Vec<String> = schema.get_item(0)?.extract()?;
    let flag: Option<bool> = schema.get_item(1)?.extract()?;
    Ok(loop_decisions::is_content_mutation_truncation(
        &name, &args, &required, flag,
    ))
}

/// Whether this call may run concurrently with its siblings.
///
/// Only when the registry knows the tool — a missing one falls through to the
/// serial path, which produces the canonical refusal — the tool opts in, the
/// tool is not destructive, and no hook could match its name. A destructive
/// call must serialise so the model sees a stable order between reading and
/// mutating; a hook-matchable one must stay serial so its approval surface is
/// honoured and a batch cannot leak several pending approvals from one turn.
#[pyfunction]
#[pyo3(name = "_is_parallel_safe_tool")]
#[pyo3(signature = (engine, tool_call, hook_match_predicate=None))]
fn is_parallel_safe_tool(
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    hook_match_predicate: Option<Bound<'_, PyAny>>,
) -> PyResult<bool> {
    let name: String = tool_call.getattr("name")?.extract()?;
    let tool = engine.getattr("tools")?.call_method1("get", (&name,))?;
    if tool.is_none() {
        return Ok(false);
    }
    let flag = |attr: &str| -> bool {
        tool.getattr(attr)
            .map(|value| value.is_truthy().unwrap_or(false))
            .unwrap_or(false)
    };
    if !flag("is_concurrent_safe") {
        return Ok(false);
    }
    if flag("is_destructive") {
        return Ok(false);
    }
    if let Some(predicate) = hook_match_predicate
        && !predicate.is_none()
        && predicate.call1((&name,))?.is_truthy()?
    {
        return Ok(false);
    }
    Ok(true)
}

/// Whether this call targets a delegation tool.
///
/// The structural check alone, without the switch or the hook steering the
/// fan-out question layers on top. Those decide whether adjacent delegations
/// run together; they do not change the fact that a delegation blocks its
/// caller on a whole nested run, and a run holding a tree slot must release it
/// around any such join or the tree can wedge at its cap.
#[pyfunction]
#[pyo3(name = "_tool_is_delegation")]
fn tool_is_delegation(engine: Bound<'_, PyAny>, tool_call: Bound<'_, PyAny>) -> PyResult<bool> {
    let name: String = tool_call.getattr("name")?.extract()?;
    let tool = engine.getattr("tools")?.call_method1("get", (&name,))?;
    if tool.is_none() {
        return Ok(false);
    }
    Ok(tool
        .getattr("is_parallel_delegation")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false))
}

/// Whether adjacent delegation calls may fan out together.
///
/// Distinct from the read fan-out: a delegation is deliberately not marked
/// concurrent-safe, because each child spawns a whole nested run, so it is
/// identified by the flag its own tool carries rather than by a name this
/// runtime knows. The width cap is applied by the caller — a cap below two
/// puts a single delegation back on the exact serial path.
#[pyfunction]
#[pyo3(name = "_is_delegation_parallel_safe")]
#[pyo3(signature = (engine, tool_call, hook_match_predicate=None))]
fn is_delegation_parallel_safe(
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    hook_match_predicate: Option<Bound<'_, PyAny>>,
) -> PyResult<bool> {
    if !rc_snapshot(&engine)?.parallel_subagents_enabled {
        return Ok(false);
    }
    if !tool_is_delegation(engine.clone(), tool_call.clone())? {
        return Ok(false);
    }
    if let Some(predicate) = hook_match_predicate
        && !predicate.is_none()
    {
        let name: String = tool_call.getattr("name")?.extract()?;
        if predicate.call1((name,))?.is_truthy()? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Build this engine's dispatcher, once.
///
/// An engine made before the dispatcher existed, or by a fixture that bypasses
/// the factories, carries none; one is built here against the engine's own
/// registry and hooks. Where the host's bag carries an error counter it is
/// passed through, so every failed dispatch is counted for the run; a bag
/// without one gets a dispatcher that counts nothing and behaves the same.
#[pyfunction]
#[pyo3(name = "_ensure_tool_dispatcher")]
fn ensure_tool_dispatcher(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let dispatch = py.import("protocore.runtime.tool_dispatch")?;
    let dispatcher_cls = dispatch.getattr("ToolDispatcher")?;
    if let Ok(existing) = engine.getattr("_tool_dispatcher")
        && existing.is_instance(&dispatcher_cls)?
    {
        return Ok(existing.unbind());
    }
    let counter = match helper_bag(&engine) {
        Some(bag) => bag
            .get_item("tool_error_counter")?
            .map(Bound::unbind)
            .unwrap_or_else(|| py.None()),
        None => py.None(),
    };
    let gate = py
        .import("protocore.runtime.tool_permission")?
        .getattr("ToolPermissionGate")?
        .call0()?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("registry", engine.getattr("tools")?)?;
    kwargs.set_item("permission_gate", gate)?;
    kwargs.set_item("hook_manager", engine.getattr("hooks")?)?;
    kwargs.set_item("tool_error_counter", counter)?;
    let dispatcher = dispatcher_cls.call((), Some(&kwargs))?;
    engine.setattr("_tool_dispatcher", &dispatcher)?;
    Ok(dispatcher.unbind())
}

// ---------------------------------------------------------------------------
// awaiting what the host owns
// ---------------------------------------------------------------------------

/// One step of a caller's own asynchronous iterator, or the end of it.
async fn next_item(shared: &Shared, iterator: &Py<PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let step = Python::attach(|py| {
        iterator
            .bind(py)
            .call_method0("__anext__")
            .map(Bound::unbind)
    })?;
    match await_py(shared, step).await {
        Ok(item) => Ok(Some(item)),
        Err(err) => {
            let done = Python::attach(|py| err.is_instance_of::<PyStopAsyncIteration>(py));
            if done { Ok(None) } else { Err(err) }
        }
    }
}

/// The asynchronous iterator behind whatever the caller handed over.
fn aiter_of(source: &Bound<'_, PyAny>) -> Py<PyAny> {
    match source.call_method0("__aiter__") {
        Ok(iterator) => iterator.unbind(),
        Err(_) => source.clone().unbind(),
    }
}

/// Pull the run's live controls in from wherever the host keeps them.
#[pyfunction]
#[pyo3(name = "_reload_live_control")]
fn reload_live_control(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let reloader = engine.getattr("reload_live_control").ok().filter(|r| !r.is_none());
    let Some(reloader) = reloader else {
        return Ok(Settled::value(py, py.None())?.into_any());
    };
    let held = engine.clone().unbind();
    let reloader = reloader.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let awaitable = Python::attach(|py| {
            reloader.bind(py).call1((held.bind(py),)).map(Bound::unbind)
        })?;
        await_py(&driven_shared, awaitable).await?;
        Python::attach(|py| Ok(py.None()))
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Write the run's live controls back to wherever the host keeps them.
#[pyfunction]
#[pyo3(name = "_persist_live_control")]
fn persist_live_control(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let persister = engine.getattr("persist_live_control").ok().filter(|p| !p.is_none());
    let Some(persister) = persister else {
        return Ok(Settled::value(py, py.None())?.into_any());
    };
    let held = engine.clone().unbind();
    let persister = persister.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let awaitable = Python::attach(|py| {
            persister.bind(py).call1((held.bind(py),)).map(Bound::unbind)
        })?;
        await_py(&driven_shared, awaitable).await?;
        Python::attach(|py| Ok(py.None()))
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Find the instruction files this run may activate, once.
#[pyfunction]
#[pyo3(name = "_populate_discovered_rules")]
fn populate_discovered_rules(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let done = |py: Python<'_>| -> PyResult<Py<PyAny>> {
        Ok(Settled::value(py, py.None())?.into_any())
    };
    if !rc_snapshot(&engine)?.rules_discovery_enabled {
        return done(py);
    }
    if engine.getattr("discovered_rules")?.is_truthy()? {
        return done(py);
    }
    let declared = rule_file_tuples(py, engine.clone())?;
    if declared.bind(py).is_truthy()? {
        let kwargs = PyDict::new(py);
        kwargs.set_item("project_roots", rule_project_roots(py, engine.clone())?)?;
        let found = py
            .import("protocore.runtime.rules_activation")?
            .call_method(
                "discover_agents_md",
                (declared, rc_of(&engine)?),
                Some(&kwargs),
            )?;
        engine.setattr("discovered_rules", found)?;
        return done(py);
    }
    let loader = engine
        .getattr("list_rule_files")
        .ok()
        .filter(|value| value.is_callable());
    let Some(loader) = loader else {
        return done(py);
    };
    let held = engine.clone().unbind();
    let loader = loader.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let loaded = Python::attach(|py| loader.bind(py).call0().map(Bound::unbind))?;
        let awaitable = Python::attach(|py| {
            let value = loaded.bind(py);
            Ok::<bool, PyErr>(
                py.import("inspect")?
                    .call_method1("isawaitable", (value,))?
                    .is_truthy()?,
            )
        })?;
        let loaded = if awaitable {
            await_py(&driven_shared, loaded).await?
        } else {
            loaded
        };
        Python::attach(|py| {
            let engine = held.bind(py);
            let files = PyList::empty(py);
            if !loaded.bind(py).is_none() {
                for item in loaded.bind(py).try_iter()? {
                    let item = item?;
                    let path: String = item.get_item(0)?.str()?.extract()?;
                    let body: String = item.get_item(1)?.str()?.extract()?;
                    files.append(PyTuple::new(py, [path, body])?)?;
                }
            }
            if files.is_empty() {
                return Ok(py.None());
            }
            let kwargs = PyDict::new(py);
            kwargs.set_item("project_roots", rule_project_roots(py, engine.clone())?)?;
            let found = py
                .import("protocore.runtime.rules_activation")?
                .call_method("discover_agents_md", (files, rc_of(engine)?), Some(&kwargs))?;
            engine.setattr("discovered_rules", found)?;
            Ok(py.None())
        })
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Fire the hooks for one event, and let none of them fail the run.
///
/// A hook that raises is isolated and recorded; the turn continues as though
/// it had allowed, because a hook is advice and a run that cannot survive bad
/// advice is worse than one that ignores it.
#[pyfunction]
#[pyo3(name = "_safe_hook_invoke")]
fn safe_hook_invoke(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    event: Bound<'_, PyAny>,
    payload: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let hooks = engine.getattr("hooks")?.unbind();
    let tenant_id: Py<PyAny> = cfg(&engine)?.getattr("tenant_id")?.unbind();
    let event_name: String = event
        .getattr("value")
        .and_then(|value| value.extract())
        .unwrap_or_else(|_| event.str().and_then(|s| s.extract()).unwrap_or_default());
    let event = event.unbind();
    let payload = payload.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let started = Python::attach(|py| {
            hooks
                .bind(py)
                .call_method1("invoke", (event.bind(py), payload.bind(py), tenant_id.bind(py)))
                .map(Bound::unbind)
        });
        let outcome = match started {
            Ok(awaitable) => await_py(&driven_shared, awaitable).await,
            Err(err) => Err(err),
        };
        Python::attach(|py| match outcome {
            Ok(result) => Ok(result),
            Err(_) => {
                warn(
                    py,
                    &format!("hook invoke raised for event={event_name}; isolating"),
                )?;
                let kwargs = PyDict::new(py);
                let allow = facade_member(
                    py,
                    "protocore.contracts.hooks",
                    "HookActionKind",
                    "ALLOW",
                )?;
                kwargs.set_item("action", allow)?;
                kwargs.set_item("reason", "hook dispatch failed")?;
                Ok(py
                    .import("protocore.contracts.hooks")?
                    .getattr("HookResult")?
                    .call((), Some(&kwargs))?
                    .unbind())
            }
        })
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Refresh the session's background tasks and wake the run for what finished.
///
/// One batched turn naming everything that completed, rather than one per
/// task: the model reads a list, and a run that slept through five of them
/// should not owe five turns to find that out.
#[pyfunction]
#[pyo3(name = "_maybe_place_background_wakes")]
fn maybe_place_background_wakes(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let empty = |py: Python<'_>| -> PyResult<Py<PyAny>> {
        Ok(Settled::value(py, PyList::empty(py).into_any().unbind())?.into_any())
    };
    let pool = engine.getattr("background_pool").ok().filter(|p| !p.is_none());
    let Some(pool) = pool else {
        return empty(py);
    };
    if !rc_snapshot(&engine)?.background_tasks_enabled {
        return empty(py);
    }
    let held = engine.clone().unbind();
    let pool = pool.unbind();
    let session_id: Py<PyAny> = cfg(&engine)?.getattr("session_id")?.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let tasks: Vec<Py<PyAny>> = Python::attach(|py| {
            pool.bind(py)
                .call_method1("list", (session_id.bind(py),))?
                .try_iter()?
                .map(|item| item.map(Bound::unbind))
                .collect::<PyResult<Vec<_>>>()
        })?;
        for task in tasks {
            let awaitable = Python::attach(|py| {
                pool.bind(py)
                    .call_method1("refresh", (task.bind(py).getattr("id")?,))
                    .map(Bound::unbind)
            })?;
            await_py(&driven_shared, awaitable).await?;
        }
        Python::attach(|py| {
            let engine = held.bind(py);
            let pool = pool.bind(py);
            let ids = PyList::new(
                py,
                pool.call_method1("drain_wakes", (session_id.bind(py),))?
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?;
            if ids.is_empty() {
                return Ok(ids.into_any().unbind());
            }
            let mut statuses: Vec<String> = Vec::new();
            for task_id in ids.iter() {
                let item = pool.call_method1("get", (&task_id,))?;
                if item.is_none() {
                    continue;
                }
                statuses.push(format!(
                    "{} {}",
                    item.getattr("id")?.str()?,
                    item.getattr("status")?.str()?
                ));
            }
            let text = format!("background tasks finished: {}", statuses.join(", "));
            let wake = Message {
                role: MessageRole::User,
                content_blocks: vec![ContentBlock::text_block(text)],
                reasoning_content: None,
                created_at: utc_now(),
                metadata: IndexMap::new(),
            };
            engine
                .getattr("history")?
                .call_method1("append", (message_to_py(py, wake)?,))?;
            if let Ok(persister) = engine.getattr("persist_session_history")
                && persister.is_callable()
            {
                persister.call1((engine,))?;
            }
            Ok(ids.into_any().unbind())
        })
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

// ---------------------------------------------------------------------------
// closing a turn
// ---------------------------------------------------------------------------

/// Close a run the model finished of its own accord.
///
/// Names the wind-down when one is running: the stop reason says so rather
/// than saying the turn simply ended, preceded by the phase change. The two
/// are different facts and a reader needs both — the run DID finish, with an
/// answer, and it finished because it was made to.
#[pyfunction]
#[pyo3(name = "_emit_voluntary_completion")]
fn emit_voluntary_completion(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let held = engine.clone().unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let finalized = Python::attach(|py| {
            py.import("protocore.runtime.soft_stop")?
                .call_method1("finalize", (held.bind(py),))
                .map(Bound::unbind)
        })?;
        if !Python::attach(|py| finalized.bind(py).is_none()) {
            emit(&driven_shared, finalized).await?;
        }
        let stop = Python::attach(|py| {
            let engine = held.bind(py);
            let soft_stop = py.import("protocore.runtime.soft_stop")?;
            let armed = soft_stop.call_method1("is_armed", (engine,))?.is_truthy()?;
            let stop_reason: String = if armed {
                soft_stop.getattr("STOP_REASON")?.extract()?
            } else {
                "end_turn".to_string()
            };
            let tokens = py_to_value(tokens_used_payload(py, engine.clone())?.bind(py))?;
            let hit_rate: f64 = engine
                .getattr("total_usage")?
                .call_method0("this_turn_cache_hit_rate")?
                .extract()?;
            event(
                py,
                EventType::MessageStop,
                &run_id_of(engine)?,
                payload(vec![
                    ("turn_id", Value::from(turn_id_of(engine)?)),
                    ("stop_reason", Value::from(stop_reason)),
                    ("tokens_used", tokens),
                    (
                        "cache_hit_rate",
                        serde_json::Number::from_f64(hit_rate)
                            .map(Value::Number)
                            .unwrap_or(Value::Null),
                    ),
                ]),
            )
        })?;
        emit(&driven_shared, stop).await?;
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Route a dispatch turn that was stopped to the cancelled terminal.
///
/// The shared teardown for every stop checkpoint in the dispatch prelude and
/// loop. The guarantee is that no NEW dispatch happens once a stop is seen:
/// tools already dispatched keep their real results, and any call whose block
/// was emitted but never dispatched is paired here, so what is stored stays
/// valid for a resume elsewhere. The caller must return immediately after
/// draining this.
#[pyfunction]
#[pyo3(name = "_emit_dispatch_cancel_teardown")]
fn emit_dispatch_cancel_teardown(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let held = engine.clone().unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let (change, stop) = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
            let engine = held.bind(py);
            pair_dangling_calls(py, engine)?;
            let from_state = engine.getattr("state")?;
            let cancelled = loop_state(py, "CANCELLED")?;
            engine.call_method1("transition_to", (cancelled.bind(py),))?;
            let change = emit_state_change(
                py,
                engine.clone(),
                from_state,
                cancelled.bind(py).clone(),
                "stop_requested",
            )?;
            let stop = event(
                py,
                EventType::MessageStop,
                &run_id_of(engine)?,
                payload(vec![
                    ("turn_id", Value::from(turn_id_of(engine)?)),
                    ("stop_reason", Value::from("cancelled")),
                ]),
            )?;
            Ok((change, stop))
        })?;
        emit(&driven_shared, change).await?;
        emit(&driven_shared, stop).await?;
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Pair every call the transcript left dangling, in place.
fn pair_dangling_calls(py: Python<'_>, engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    let placeholder: String = rc_of(engine)?
        .getattr("tool_result_interrupted_placeholder")?
        .extract()?;
    let history = engine.getattr("history")?;
    synthesize_missing_tool_results_py(py, history, &placeholder)
}

// ---------------------------------------------------------------------------
// moving to another provider
// ---------------------------------------------------------------------------

/// The adapter's verdict on this failure, or nothing when it carries none.
///
/// Read through attributes. The adapters pin their classification onto the
/// error they raise, and reading it without naming the type is what lets the
/// decision live beside the loop that acts on it while the taxonomy stays
/// where the vendors are.
#[pyfunction]
#[pyo3(name = "_classified_failure_reason")]
fn classified_failure_reason(exc: Bound<'_, PyAny>) -> PyResult<String> {
    let Ok(classified) = exc.getattr("classified") else {
        return Ok(String::new());
    };
    if classified.is_none() {
        return Ok(String::new());
    }
    let Ok(reason) = classified.getattr("reason") else {
        return Ok(String::new());
    };
    if reason.is_none() {
        return Ok(String::new());
    }
    match reason.getattr("value") {
        Ok(value) => value.str()?.extract(),
        Err(_) => reason.str()?.extract(),
    }
}

/// May this failure be answered by moving to the next provider?
#[pyfunction]
#[pyo3(name = "_reason_permits_provider_advance")]
fn reason_permits_provider_advance(py: Python<'_>, exc: Bound<'_, PyAny>) -> PyResult<bool> {
    let llm = py.import("protocore.contracts.llm")?;
    let own_answer = exc.is_instance(&llm.getattr("LLMRateLimitError")?)?
        || exc.is_instance(&llm.getattr("LLMTimeoutError")?)?;
    Ok(loop_decisions::reason_permits_provider_advance(
        own_answer,
        &classified_failure_reason(exc)?,
    ))
}

/// Move this run onto the next provider, and name it.
///
/// An empty name — the run stays where it is and the caller falls through to
/// the recovery it already has — covers every way the step is unavailable: no
/// chain configured, a failure class this list must not answer, the advance
/// budget spent, or no rung left. Collapsing them is deliberate: the caller's
/// next branch is the same in all four, and why each happened is already on
/// the record through the chain's own accounting.
///
/// The whole provider moves. Rebinding only the model name would leave the
/// previous vendor's endpoint and key in place, holding a name that endpoint
/// does not serve.
#[pyfunction]
#[pyo3(name = "_advance_provider_chain")]
#[pyo3(signature = (engine, exc, *, kind))]
fn advance_provider_chain(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    exc: Bound<'_, PyAny>,
    kind: &str,
) -> PyResult<Py<PyAny>> {
    let nowhere = |py: Python<'_>| -> PyResult<Py<PyAny>> {
        Ok(Settled::value(py, PyString::new(py, "").into_any().unbind())?.into_any())
    };
    let chain = engine.getattr("provider_chain")?;
    if chain.is_none() {
        return nowhere(py);
    }
    if !reason_permits_provider_advance(py, exc)? {
        return nowhere(py);
    }
    let advances: i64 = engine.getattr("_provider_chain_advances")?.extract()?;
    if advances >= rc_snapshot(&engine)?.llm_provider_chain_max_advances {
        return nowhere(py);
    }
    let held = engine.clone().unbind();
    let chain = chain.unbind();
    let kind = kind.to_string();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let awaitable = Python::attach(|py| {
            let kwargs = PyDict::new(py);
            kwargs.set_item("reason", &kind)?;
            chain
                .bind(py)
                .call_method("advance", (), Some(&kwargs))
                .map(Bound::unbind)
        })?;
        let moved = await_py(&driven_shared, awaitable).await?;
        Python::attach(|py| {
            if !moved.bind(py).is_truthy()? {
                return Ok(PyString::new(py, "").into_any().unbind());
            }
            let engine = held.bind(py);
            let chain = chain.bind(py);
            engine.setattr("_provider_chain_advances", advances + 1)?;
            engine.setattr("llm", chain.call_method0("current")?)?;
            let name = chain.call_method0("current_model_name")?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("model_name", &name)?;
            let rebuilt = py
                .import("dataclasses")?
                .call_method("replace", (engine.getattr("config")?,), Some(&kwargs))?;
            engine.setattr("config", rebuilt)?;
            Ok(name.unbind())
        })
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

// ---------------------------------------------------------------------------
// the stream a turn reads
// ---------------------------------------------------------------------------

/// Adapt either shape of provider stream to the deltas the loop reads.
///
/// One adapter emits deltas natively; another emits stream events. The first
/// item decides which, and everything after it is read the same way.
#[pyfunction]
#[pyo3(name = "_as_provider_deltas")]
fn as_provider_deltas(py: Python<'_>, upstream: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let source = upstream.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        // The caller may hand over the iterator itself or something that has
        // to be awaited for one.
        let awaited = Python::attach(|py| {
            Ok::<bool, PyErr>(
                py.import("inspect")?
                    .call_method1("iscoroutine", (source.bind(py),))?
                    .is_truthy()?,
            )
        })?;
        let source = if awaited {
            await_py(&driven_shared, source).await?
        } else {
            source
        };
        let iterator = Python::attach(|py| aiter_of(source.bind(py)));
        let Some(first) = next_item(&driven_shared, &iterator).await? else {
            return Ok(());
        };
        let shape = Python::attach(|py| -> PyResult<u8> {
            let llm = py.import("protocore.contracts.llm")?;
            if first.bind(py).is_instance(&llm.getattr("ProviderDelta")?)? {
                return Ok(0);
            }
            if first.bind(py).is_instance(&llm.getattr("LLMStreamEvent")?)? {
                return Ok(1);
            }
            Ok(2)
        })?;
        match shape {
            0 => {
                emit(&driven_shared, first).await?;
                while let Some(item) = next_item(&driven_shared, &iterator).await? {
                    let is_delta = Python::attach(|py| {
                        item.bind(py)
                            .is_instance(&py.import("protocore.contracts.llm")?.getattr("ProviderDelta")?)
                    })?;
                    if is_delta {
                        emit(&driven_shared, item).await?;
                    }
                }
            }
            1 => {
                let mut pending = Some(first);
                loop {
                    let item = match pending.take() {
                        Some(item) => item,
                        None => match next_item(&driven_shared, &iterator).await? {
                            Some(item) => item,
                            None => break,
                        },
                    };
                    let translated = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
                        let llm = py.import("protocore.contracts.llm")?;
                        if !item.bind(py).is_instance(&llm.getattr("LLMStreamEvent")?)? {
                            return Ok(None);
                        }
                        let read: protocore::contracts::llm::LLMStreamEvent =
                            read_model(item.bind(py), "LLMStreamEvent")?;
                        let Some(delta) = delta_bridge::event_to_provider_delta(&read) else {
                            return Ok(None);
                        };
                        Ok(Some(wrap_model(
                            py,
                            "protocore.contracts.llm",
                            "ProviderDelta",
                            &delta,
                        )?))
                    })?;
                    if let Some(delta) = translated {
                        emit(&driven_shared, delta).await?;
                    }
                }
            }
            _ => {
                Python::attach(|py| {
                    let name = first.bind(py).get_type().name()?;
                    warn(py, &format!("unknown LLM stream item type: {name}"))
                })?;
            }
        }
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Wrap a stream with a per-step idle and stall watchdog.
///
/// Every step is given a budget; when it runs out the upstream is presumed
/// hung and the stream ends in the idle failure the caller maps to the
/// terminal path. A gap that crosses the softer threshold is recorded without
/// aborting, so a stream that recovers stays alive and is still visible.
///
/// The budget is reasoning-aware: once the upstream has produced a thinking
/// delta every later step waits the longer budget instead, and the first
/// non-reasoning delta puts it back. A model that sits silent for a minute and
/// a half while thinking is not a hang, and the earlier flat cap ended those
/// streams before the model could finish; a transport heartbeat is deliberately
/// transparent, resetting the clock without collapsing the longer window while
/// the provider is still thinking. The failure names which budget was active,
/// so a true hang and a long thought are told apart when one does fire.
#[pyfunction]
#[pyo3(name = "_iter_with_idle_watchdog")]
#[pyo3(signature = (source, *, idle_timeout, stall_threshold, reasoning_idle_timeout=None))]
fn iter_with_idle_watchdog(
    py: Python<'_>,
    source: Bound<'_, PyAny>,
    idle_timeout: f64,
    stall_threshold: f64,
    reasoning_idle_timeout: Option<f64>,
) -> PyResult<Py<PyAny>> {
    let iterator = aiter_of(&source);
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let mut last_delta_at: Option<f64> = None;
        let mut in_reasoning_window = false;
        loop {
            // Reasoning-extended only after a thinking delta has been seen, and
            // only until the next non-reasoning one lands, so the baseline
            // stays tight for an ordinary stream.
            let active_timeout = match reasoning_idle_timeout {
                Some(extended) if in_reasoning_window => extended,
                _ => idle_timeout,
            };
            let waited = Python::attach(|py| {
                let asyncio = py.import("asyncio")?;
                let step = iterator.bind(py).call_method0("__anext__")?;
                let kwargs = PyDict::new(py);
                kwargs.set_item("timeout", active_timeout)?;
                asyncio
                    .call_method("wait_for", (step,), Some(&kwargs))
                    .map(Bound::unbind)
            })?;
            let delta = match await_py(&driven_shared, waited).await {
                Ok(delta) => delta,
                Err(err) => {
                    let (done, timed_out) = Python::attach(|py| {
                        (
                            err.is_instance_of::<PyStopAsyncIteration>(py),
                            err.is_instance_of::<pyo3::exceptions::PyTimeoutError>(py),
                        )
                    });
                    if done {
                        return Ok(());
                    }
                    if !timed_out {
                        return Err(err);
                    }
                    return Err(Python::attach(|py| {
                        let hint = if in_reasoning_window { "reasoning" } else { "baseline" };
                        let message = format!(
                            "LLM stream idle for >{active_timeout:.1}s (window={hint}, last_delta_seen=thinking={}) — terminating",
                            if in_reasoning_window { "True" } else { "False" }
                        );
                        py.import("protocore.contracts.llm")
                            .and_then(|llm| llm.getattr("LLMStreamIdleError"))
                            .and_then(|cls| cls.call1((message.clone(),)))
                            .map(PyErr::from_value)
                            .unwrap_or_else(|_| PyRuntimeError::new_err(message))
                    }));
                }
            };
            let now: f64 = Python::attach(|py| {
                py.import("asyncio")?
                    .call_method0("get_event_loop")?
                    .call_method0("time")?
                    .extract()
            })?;
            if let Some(previous) = last_delta_at {
                let gap = now - previous;
                if gap > stall_threshold {
                    Python::attach(|py| {
                        let window = if in_reasoning_window { "reasoning" } else { "baseline" };
                        warn(
                            py,
                            &format!(
                                "DIAG llm_stream.stall gap_s={gap:.1} stall_threshold_s={stall_threshold:.1} active_timeout_s={active_timeout:.1} window={window}"
                            ),
                        )
                    })?;
                }
            }
            // The window is updated AFTER the delta is seen, so the next wait
            // honours the new state.
            let kind = Python::attach(|py| -> PyResult<String> {
                let kind = delta.bind(py).getattr("kind")?;
                match kind.getattr("value") {
                    Ok(value) => value.str()?.extract(),
                    Err(_) => kind.str()?.extract(),
                }
            })?;
            if kind == "thinking" {
                if !in_reasoning_window {
                    Python::attach(|py| {
                        warn(
                            py,
                            &format!(
                                "DIAG llm_stream.reasoning_window_open idle_timeout_s={idle_timeout:.1} reasoning_idle_timeout_s={}",
                                match reasoning_idle_timeout {
                                    Some(value) => value.to_string(),
                                    None => "None".to_string(),
                                }
                            ),
                        )
                    })?;
                }
                in_reasoning_window = true;
            } else if kind == "progress" {
                // A transport heartbeat resets the clock and nothing else.
            } else if in_reasoning_window {
                Python::attach(|py| {
                    warn(
                        py,
                        &format!("DIAG llm_stream.reasoning_window_close delta_kind={kind}"),
                    )
                })?;
                in_reasoning_window = false;
            }
            last_delta_at = Some(now);
            emit(&driven_shared, delta).await?;
        }
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

// ---------------------------------------------------------------------------
// the skills a run is offered
// ---------------------------------------------------------------------------

/// The catalogue block, built at most once per run.
///
/// A reminder listing the account's enabled skills, over budget degrading
/// deterministically to call shapes only. Cached on the engine, so the store
/// round-trip and the count are paid on the first turn and later turns reuse
/// the byte-identical block — which is what preserves the cached prompt prefix.
/// A set of skills that changes mid-run keeps the first turn's catalogue,
/// which is the point of building it once.
///
/// A failure at any step is isolated and recorded; the run continues without a
/// catalogue rather than failing for want of one.
#[pyfunction]
#[pyo3(name = "_ensure_run_skill_catalog")]
fn ensure_run_skill_catalog(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let settled = |py: Python<'_>, block: &str| -> PyResult<Py<PyAny>> {
        Ok(Settled::value(py, PyString::new(py, block).into_any().unbind())?.into_any())
    };
    let rc = rc_snapshot(&engine)?;
    let cached = engine.getattr("_skill_catalog_block")?;
    if !cached.is_none() && !rc.skills_hot_reload_enabled {
        return settled(py, &cached.extract::<String>()?);
    }
    let store = engine.getattr("skills")?;
    if store.is_none() {
        engine.setattr("_skill_catalog_block", "")?;
        return settled(py, "");
    }

    let held = engine.clone().unbind();
    let store = store.unbind();
    let account_id: Py<PyAny> = cfg(&engine)?.getattr("account_id")?.unbind();
    let run_id = run_id_of(&engine)?;
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let listed = Python::attach(|py| {
            store
                .bind(py)
                .call_method1("list", (account_id.bind(py),))
                .map(Bound::unbind)
        });
        let entries: Py<PyAny> = match listed {
            Ok(awaitable) => match await_py(&driven_shared, awaitable).await {
                Ok(entries) => entries,
                Err(_) => Python::attach(|py| -> PyResult<Py<PyAny>> {
                    warn(py, &format!("DIAG skill_catalog.list_failed run_id={run_id}"))?;
                    Ok(PyList::empty(py).into_any().unbind())
                })?,
            },
            Err(_) => Python::attach(|py| -> PyResult<Py<PyAny>> {
                warn(py, &format!("DIAG skill_catalog.list_failed run_id={run_id}"))?;
                Ok(PyList::empty(py).into_any().unbind())
            })?,
        };
        let entries = Python::attach(|py| -> PyResult<Py<PyAny>> {
            Ok(PyList::new(
                py,
                entries.bind(py).try_iter()?.collect::<PyResult<Vec<_>>>()?,
            )?
            .into_any()
            .unbind())
        })?;

        // Project pins are surfaced by default, so any that the enabled list
        // dropped are fetched and appended before the block is rendered.
        let entries = merge_pinned(&driven_shared, &held, &store, entries).await?;

        let block = Python::attach(|py| -> PyResult<String> {
            let engine = held.bind(py);
            let rc = rc_snapshot(engine)?;
            let mut read: Vec<SkillIndexEntry> = Vec::new();
            for item in entries.bind(py).try_iter()? {
                read.push(read_model(&item?, "SkillIndexEntry")?);
            }
            let ordered = skill_index::ordered(&read);
            if ordered.is_empty() {
                return Ok(String::new());
            }
            let full = skill_index::render_full(&ordered);
            let budget = skill_index::derive_skill_index_budget_tokens(
                rc.model_context_window,
                rc.skill_index_budget_ratio,
            );
            if budget <= 0 {
                return Ok(full);
            }
            // The provider's own counter when it has one; otherwise the
            // conservative four-characters-per-token baseline.
            let counted: i64 = engine
                .getattr("llm")
                .and_then(|llm| llm.call_method1("count_tokens", (full.as_str(),)))
                .and_then(|value| value.extract::<i64>())
                .unwrap_or_else(|_| std::cmp::max(1, full.chars().count() as i64 / 4));
            if counted <= budget {
                return Ok(full);
            }
            Ok(skill_index::render_names_only(&ordered))
        })?;

        Python::attach(|py| {
            held.bind(py).setattr("_skill_catalog_block", &block)?;
            Ok(PyString::new(py, &block).into_any().unbind())
        })
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Force the project's pinned skills into the catalogue's entries.
///
/// The enabled list is the baseline and each pin missing from it is fetched
/// and appended, in one round-trip for the missing names. A pin surfaces a
/// skill; it does not restrict anything, so existing entries come back
/// unchanged, and a pin naming a skill that no longer exists is skipped
/// because surfacing is best-effort and never fails a run.
///
/// The fetch asks only for skills that are still enabled: one an operator
/// switched off account-wide stays off the catalogue even where a project
/// holds a stale pin for its name.
async fn merge_pinned(
    shared: &Shared,
    engine: &Py<PyAny>,
    store: &Py<PyAny>,
    entries: Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    let (pinned_names, missing, account_id, run_id) =
        Python::attach(|py| -> PyResult<(Vec<String>, Vec<String>, Py<PyAny>, String)> {
            let engine = engine.bind(py);
            // Declared as an unordered set, so the order the missing names are
            // asked for is the set's own — the same one the reference walks.
            let mut pinned_names: Vec<String> = Vec::new();
            for item in cfg(engine)?.getattr("pinned_skill_names")?.try_iter()? {
                pinned_names.push(item?.extract()?);
            }
            let mut present: HashSet<String> = HashSet::new();
            for item in entries.bind(py).try_iter()? {
                present.insert(item?.getattr("name")?.extract()?);
            }
            let missing: Vec<String> = pinned_names
                .iter()
                .filter(|name| !present.contains(*name))
                .cloned()
                .collect();
            Ok((
                pinned_names,
                missing,
                cfg(engine)?.getattr("account_id")?.unbind(),
                run_id_of(engine)?,
            ))
        })?;
    if pinned_names.is_empty() || missing.is_empty() {
        return Ok(entries);
    }
    let started = Python::attach(|py| {
        store
            .bind(py)
            .call_method1(
                "list_enabled_subset",
                (account_id.bind(py), PyList::new(py, &missing)?),
            )
            .map(Bound::unbind)
    });
    let fetched = match started {
        Ok(awaitable) => await_py(shared, awaitable).await,
        Err(err) => Err(err),
    };
    let Ok(fetched) = fetched else {
        return Python::attach(|py| -> PyResult<Py<PyAny>> {
            warn(
                py,
                &format!("DIAG skill_catalog.pinned_subset_failed run_id={run_id}"),
            )?;
            Ok(entries)
        });
    };
    Python::attach(|py| {
        let wanted: HashSet<&String> = pinned_names.iter().collect();
        let mut seen: HashSet<String> = HashSet::new();
        let out = PyList::new(
            py,
            entries.bind(py).try_iter()?.collect::<PyResult<Vec<_>>>()?,
        )?;
        for item in fetched.bind(py).try_iter()? {
            let item = item?;
            let name: String = item.getattr("name")?.extract()?;
            if !wanted.contains(&name) || seen.contains(&name) {
                continue;
            }
            seen.insert(name);
            out.append(item)?;
        }
        Ok(out.into_any().unbind())
    })
}

/// Force the project's pinned skills into a caller's own entry list.
#[pyfunction]
#[pyo3(name = "_merge_pinned_skills")]
fn merge_pinned_skills(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    store: Bound<'_, PyAny>,
    entries: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let store = store.unbind();
    let entries = PyList::new(py, entries.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
        .into_any()
        .unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move { merge_pinned(&driven_shared, &held, &store, entries).await };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Load the body of every skill this turn's message triggered.
///
/// Rebuilt every turn from this turn's own message rather than cached like the
/// run-stable catalogue, so a trigger in a later turn still loads its body.
/// Held to the same per-run cap as the manifest-driven skills; a missing or
/// disabled one is skipped.
#[pyfunction]
#[pyo3(name = "_load_triggered_skill_bodies")]
fn load_triggered_skill_bodies(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    store: Bound<'_, PyAny>,
    user_text: &str,
) -> PyResult<Py<PyAny>> {
    let empty = |py: Python<'_>| -> PyResult<Py<PyAny>> {
        Ok(Settled::value(py, PyList::empty(py).into_any().unbind())?.into_any())
    };
    if user_text.is_empty() {
        return empty(py);
    }
    // Named once each, in the order the message names them.
    let mut unique: Vec<String> = Vec::new();
    for name in loop_decisions::triggered_command_names(user_text) {
        let normalised = name.trim().to_string();
        if normalised.is_empty() || unique.contains(&normalised) {
            continue;
        }
        unique.push(normalised);
    }
    if unique.is_empty() {
        return empty(py);
    }
    let cap = usize::try_from(rc_snapshot(&engine)?.max_skills_per_run).unwrap_or(0);
    unique.truncate(cap);
    let held = engine.unbind();
    let store = store.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let out: Py<PyAny> =
            Python::attach(|py| Ok::<Py<PyAny>, PyErr>(PyList::empty(py).into_any().unbind()))?;
        for skill_name in unique {
            let bundle = resolve_bundle(&driven_shared, &held, &store, &skill_name).await?;
            Python::attach(|py| -> PyResult<()> {
                if !bundle.bind(py).is_none() {
                    out.bind(py).call_method1("append", (bundle.bind(py),))?;
                }
                Ok(())
            })?;
        }
        Ok(out)
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Resolve one trigger to the skill it names.
///
/// The direct load first, which serves a store that accepts a name or an
/// identifier, then a lookup by name followed by a load by identifier for one
/// that only accepts the latter. A failure is recorded and yields nothing, and
/// the turn simply drops the trigger.
///
/// The skill bank is account-wide, so every lookup keys on the account rather
/// than on the scope, which differ on a non-default deployment. This is the
/// path one skill chains another through, and a scope-keyed lookup here would
/// silently drop every chained body.
async fn resolve_bundle(
    shared: &Shared,
    engine: &Py<PyAny>,
    store: &Py<PyAny>,
    skill_name: &str,
) -> PyResult<Py<PyAny>> {
    let account_id = Python::attach(|py| -> PyResult<Py<PyAny>> {
        Ok(cfg(engine.bind(py))?.getattr("account_id")?.unbind())
    })?;
    let started = Python::attach(|py| {
        store
            .bind(py)
            .call_method1("load", (account_id.bind(py), skill_name))
            .map(Bound::unbind)
    });
    let loaded = match started {
        Ok(awaitable) => await_py(shared, awaitable).await,
        Err(err) => Err(err),
    };
    match loaded {
        Ok(bundle) => return Ok(bundle),
        Err(err) => {
            let recoverable = Python::attach(|py| {
                let not_found = py
                    .import("protocore.contracts.skills")
                    .and_then(|m| m.getattr("SkillNotFoundError"))
                    .map(|cls| err.is_instance(py, &cls))
                    .unwrap_or(false);
                not_found || err.is_instance_of::<pyo3::exceptions::PyKeyError>(py)
            });
            if !recoverable {
                return Python::attach(|py| -> PyResult<Py<PyAny>> {
                    warn(
                        py,
                        &format!(
                            "DIAG skill_index.trigger_load_failed name={skill_name} account_id={}",
                            account_id.bind(py).str()?
                        ),
                    )?;
                    Ok(py.None())
                });
            }
        }
    }

    let started = Python::attach(|py| {
        store
            .bind(py)
            .call_method1(
                "list_subset",
                (account_id.bind(py), PyList::new(py, [skill_name])?),
            )
            .map(Bound::unbind)
    });
    let entries = match started {
        Ok(awaitable) => await_py(shared, awaitable).await,
        Err(err) => Err(err),
    };
    let Ok(entries) = entries else {
        return Python::attach(|py| -> PyResult<Py<PyAny>> {
            warn(
                py,
                &format!(
                    "DIAG skill_index.trigger_subset_failed name={skill_name} account_id={}",
                    account_id.bind(py).str()?
                ),
            )?;
            Ok(py.None())
        });
    };
    let first = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
        Ok(entries
            .bind(py)
            .try_iter()?
            .next()
            .transpose()?
            .map(Bound::unbind))
    })?;
    let Some(first) = first else {
        return Python::attach(|py| -> PyResult<Py<PyAny>> {
            warn(
                py,
                &format!(
                    "DIAG skill_index.trigger_not_found name={skill_name} account_id={}",
                    account_id.bind(py).str()?
                ),
            )?;
            Ok(py.None())
        });
    };
    let started = Python::attach(|py| {
        store
            .bind(py)
            .call_method1(
                "load",
                (account_id.bind(py), first.bind(py).getattr("id")?),
            )
            .map(Bound::unbind)
    });
    let bundle = match started {
        Ok(awaitable) => await_py(shared, awaitable).await,
        Err(err) => Err(err),
    };
    match bundle {
        Ok(bundle) => Ok(bundle),
        Err(_) => Python::attach(|py| -> PyResult<Py<PyAny>> {
            warn(
                py,
                &format!(
                    "DIAG skill_index.trigger_load_by_id_failed name={skill_name} account_id={}",
                    account_id.bind(py).str()?
                ),
            )?;
            Ok(py.None())
        }),
    }
}

/// Resolve one trigger to the skill it names.
#[pyfunction]
#[pyo3(name = "_resolve_skill_bundle")]
fn resolve_skill_bundle(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    store: Bound<'_, PyAny>,
    skill_name: &str,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let store = store.unbind();
    let skill_name = skill_name.to_string();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move { resolve_bundle(&driven_shared, &held, &store, &skill_name).await };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

// ---------------------------------------------------------------------------
// making room
// ---------------------------------------------------------------------------

/// Drive one compaction attempt, saying what it started and what it freed.
///
/// The forced pass runs both tiers unconditionally and is what the emergency
/// branch and the per-iteration gate take; the routine one is gated. What
/// started it rides both envelopes, so a reader can tell an emergency from a
/// routine pass without inferring it.
///
/// A tail protected from this index down is the just-executed batch, whatever
/// its size: it is exempt on top of the keep window, so a batch wider than
/// that window does not have its fresh, unconsumed results summarised before
/// the next stream can read them.
#[pyfunction]
#[pyo3(name = "_run_compaction")]
#[pyo3(signature = (engine, *, force=false, reason="routine".to_string(), protect_tail_from_index=None))]
fn run_compaction(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    force: bool,
    reason: String,
    protect_tail_from_index: Option<i64>,
) -> PyResult<Py<PyAny>> {
    let held = engine.clone().unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let opening = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
            let engine = held.bind(py);
            let from_state = engine.getattr("state")?;
            let compacting = loop_state(py, "COMPACTING")?;
            engine.call_method1("transition_to", (compacting.bind(py),))?;
            let change = emit_state_change(
                py,
                engine.clone(),
                from_state,
                compacting.bind(py).clone(),
                &format!("compaction_triggered:{reason}"),
            )?;
            // What crossed the threshold is what the transcript holds now, and
            // the threshold reported is the trigger boundary rather than the
            // bare window — conflating the two made the record incoherent.
            let rc = snapshot_from_py(&engine.getattr("context_manager")?.getattr("_rc")?)?;
            let budgets = budgets::derive_budgets(&rc);
            let history = history_messages(engine)?;
            let tokens_before = manager::estimate_history_tokens(&history, &rc);
            let started = event(
                py,
                EventType::CompactionStarted,
                &run_id_of(engine)?,
                payload(vec![
                    ("reason", Value::from(reason.clone())),
                    ("tokens_before", Value::from(tokens_before)),
                    (
                        "trigger_threshold",
                        Value::from(budgets.compaction_trigger_tokens),
                    ),
                    (
                        "emergency_threshold",
                        Value::from(budgets.compaction_emergency_tokens),
                    ),
                    ("history_messages", Value::from(history.len() as i64)),
                    (
                        "holds_settled",
                        Value::Bool(rc_snapshot(engine)?.run_settled_enabled),
                    ),
                ]),
            )?;
            Ok(vec![change, started])
        })?;
        for envelope in opening {
            emit(&driven_shared, envelope).await?;
        }

        let before_compact = Python::attach(|py| {
            let engine = held.bind(py);
            let hooked = PyDict::new(py);
            hooked.set_item("reason", &reason)?;
            let fired = py
                .import("protocore.runtime.correctness_bind")?
                .call_method1("fire_typed_hook", (engine, "before_compact", hooked))?;
            Ok::<Py<PyAny>, PyErr>(fired.get_item(1)?.unbind())
        })?;
        if !Python::attach(|py| before_compact.bind(py).is_none()) {
            emit(&driven_shared, before_compact).await?;
        }

        let started = Python::attach(|py| {
            let engine = held.bind(py);
            let manager = engine.getattr("context_manager")?;
            let call = manager.getattr(if force {
                "force_compaction"
            } else {
                "run_compaction"
            })?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("history", engine.getattr("history")?)?;
            kwargs.set_item("compaction_state", engine.getattr("compaction_state")?)?;
            kwargs.set_item("tenant_id", cfg(engine)?.getattr("tenant_id")?)?;
            kwargs.set_item("model_name", cfg(engine)?.getattr("model_name")?)?;
            kwargs.set_item(
                "observability",
                observability_context(py, engine.clone(), "structured", "compaction")?,
            )?;
            kwargs.set_item("protect_tail_from_index", protect_tail_from_index)?;
            call.call((), Some(&kwargs)).map(Bound::unbind)
        })?;
        let attempt = match await_py(&driven_shared, started).await {
            Ok(attempt) => attempt,
            Err(err) => {
                let exhausted = Python::attach(|py| {
                    py.import("protocore.runtime.context.compaction")
                        .and_then(|m| m.getattr("CompactionExhaustedError"))
                        .map(|cls| err.is_instance(py, &cls))
                        .unwrap_or(false)
                });
                if !exhausted {
                    return Err(err);
                }
                let ending = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
                    let engine = held.bind(py);
                    let message: String = err.value(py).str()?.extract()?;
                    let from_state = engine.getattr("state")?;
                    let failed = loop_state(py, "FAILED")?;
                    engine.call_method1("transition_to", (failed.bind(py),))?;
                    let change = emit_state_change(
                        py,
                        engine.clone(),
                        from_state,
                        failed.bind(py).clone(),
                        &message,
                    )?;
                    let error = event(
                        py,
                        EventType::Error,
                        &run_id_of(engine)?,
                        payload(vec![
                            ("kind", Value::from("compaction_exhausted")),
                            ("message", Value::from(message)),
                        ]),
                    )?;
                    Ok(vec![change, error])
                })?;
                for envelope in ending {
                    emit(&driven_shared, envelope).await?;
                }
                return Ok(());
            }
        };

        let completed = Python::attach(|py| {
            let engine = held.bind(py);
            let attempt = attempt.bind(py);
            let tier = |name: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
                let value = attempt.getattr(name)?;
                Ok(if value.is_none() { None } else { Some(value) })
            };
            let tier1 = tier("tier1")?;
            let tier2 = tier("tier2")?;
            let freed = match &tier1 {
                Some(tier) => tier.getattr("tokens_freed")?.extract::<i64>()?,
                None => 0,
            };
            let summarised = match &tier2 {
                Some(tier) => tier.getattr("turns_summarised")?.extract::<i64>()?,
                None => 0,
            };
            let blobs = match &tier1 {
                Some(tier) => Value::Array(
                    tier.getattr("blob_refs_created")?
                        .try_iter()?
                        .map(|item| Ok(Value::from(item?.extract::<String>()?)))
                        .collect::<PyResult<Vec<Value>>>()?,
                ),
                None => Value::Array(Vec::new()),
            };
            event(
                py,
                EventType::CompactionCompleted,
                &run_id_of(engine)?,
                payload(vec![
                    ("reason", Value::from(reason.clone())),
                    (
                        "tokens_before",
                        Value::from(attempt.getattr("tokens_before")?.extract::<i64>()?),
                    ),
                    (
                        "tokens_after",
                        Value::from(attempt.getattr("tokens_after")?.extract::<i64>()?),
                    ),
                    ("tier1_freed", Value::from(freed)),
                    ("tier2_summarised", Value::from(summarised)),
                    ("blob_refs_created", blobs),
                ]),
            )
        })?;
        emit(&driven_shared, completed).await?;

        let after_compact = Python::attach(|py| {
            let engine = held.bind(py);
            let hooked = PyDict::new(py);
            hooked.set_item("reason", &reason)?;
            let fired = py
                .import("protocore.runtime.correctness_bind")?
                .call_method1("fire_typed_hook", (engine, "after_compact", hooked))?;
            Ok::<Py<PyAny>, PyErr>(fired.get_item(1)?.unbind())
        })?;
        if !Python::attach(|py| after_compact.bind(py).is_none()) {
            emit(&driven_shared, after_compact).await?;
        }

        let usage = Python::attach(|py| {
            let engine = held.bind(py);
            let attempt = attempt.bind(py);
            let read = |name: &str| -> i64 {
                attempt
                    .getattr(name)
                    .and_then(|value| value.extract::<i64>())
                    .unwrap_or(0)
            };
            let kwargs = PyDict::new(py);
            kwargs.set_item("kind", "compaction")?;
            kwargs.set_item("input_tokens", read("tokens_before"))?;
            kwargs.set_item("output_tokens", read("tokens_after"))?;
            kwargs.set_item("success", true)?;
            py.import("protocore.runtime.correctness_bind")?
                .call_method("commit_usage", (engine,), Some(&kwargs))
                .map(Bound::unbind)
        })?;
        if !Python::attach(|py| usage.bind(py).is_none()) {
            emit(&driven_shared, usage).await?;
        }

        // The last real prompt measurement now describes a transcript that no
        // longer exists. Clearing it stops the gate re-firing on a stale high
        // mark: the freshly shrunk transcript is re-measured by the cheap
        // estimate until the next call reports a new one.
        let persisting = Python::attach(|py| {
            let engine = held.bind(py);
            engine.setattr("last_observed_prompt_tokens", 0_i64)?;
            engine.call_method0("_persist_snapshot").map(Bound::unbind)
        })?;
        await_py(&driven_shared, persisting).await?;

        let resumed = Python::attach(|py| {
            let engine = held.bind(py);
            let from_state = engine.getattr("state")?;
            let running = loop_state(py, "RUNNING")?;
            engine.call_method1("transition_to", (running.bind(py),))?;
            emit_state_change(
                py,
                engine.clone(),
                from_state,
                running.bind(py).clone(),
                "compaction_completed",
            )
        })?;
        emit(&driven_shared, resumed).await?;
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Rebuild the context bundle after a recovery step changed the transcript.
///
/// Taken by the path that just compacted and by the one that appended a
/// synthetic resume prompt. The catalogue block is the run's once-built value
/// rather than a fresh one, so a rebuild mid-run cannot bust the cached prompt
/// prefix.
#[pyfunction]
#[pyo3(name = "_rebuild_context_for_recovery")]
fn rebuild_context_for_recovery(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let held = engine.clone().unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let catalog = Python::attach(|py| ensure_run_skill_catalog(py, held.bind(py).clone()))?;
        let catalog = await_py(&driven_shared, catalog).await?;
        Python::attach(|py| {
            let engine = held.bind(py);
            let tools = effective_surface(py, engine)?;
            let view = llm_history(py, engine.clone())?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("history", view.bind(py).get_item(0)?)?;
            kwargs.set_item("tools", tools)?;
            kwargs.set_item(
                "system_prompt_sections",
                cfg(engine)?.getattr("system_prompt_sections")?,
            )?;
            kwargs.set_item("skill_index_block", catalog.bind(py))?;
            kwargs.set_item("skills_loaded", engine.getattr("_skill_loaded_bundles")?)?;
            engine
                .getattr("context_manager")?
                .call_method("build_context", (), Some(&kwargs))
                .map(Bound::unbind)
        })
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// The tool surface this turn advertises, with the floor already applied.
fn effective_surface<'py>(
    py: Python<'py>,
    engine: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let latest = engine.getattr("latest_user_message")?;
    let query = if latest.is_none() {
        String::new()
    } else {
        latest.getattr("text")?.extract()?
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("tenant_id", cfg(engine)?.getattr("tenant_id")?)?;
    kwargs.set_item("policy", engine.getattr("effective_tool_policy")?)?;
    kwargs.set_item("query", query)?;
    kwargs.set_item("top_k", rc_snapshot(engine)?.tool_retrieval_top_k)?;
    let surface = engine
        .getattr("tools")?
        .call_method("compute_effective_surface", (), Some(&kwargs))?;
    PyList::new(py, surface.try_iter()?.collect::<PyResult<Vec<_>>>()?)
}

// ---------------------------------------------------------------------------
// whether the reader got an answer
// ---------------------------------------------------------------------------

/// The characters of content THIS run wrote, gathered per target file.
#[pyfunction]
#[pyo3(name = "_run_written_content_by_path")]
fn run_written_content_by_path(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let rc = rc_snapshot(&engine)?;
    let written = loop_decisions::run_written_content_by_path(
        &history_messages(&engine)?,
        &rc.terminal_tool_nudge_file_write_tool_names,
    );
    let out = PyDict::new(py);
    for (path, chars) in written {
        out.set_item(path, chars)?;
    }
    Ok(out.into_any().unbind())
}

/// The file this run's answer merely points at, and by how much.
#[pyfunction]
#[pyo3(name = "_pointer_answer_evidence")]
fn pointer_answer_evidence(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let terminal = expected_terminal_tool(&engine)?.unwrap_or_default();
    match loop_decisions::pointer_answer_evidence(
        &history_messages(&engine)?,
        &rc_snapshot(&engine)?,
        &terminal,
    ) {
        None => Ok(py.None()),
        Some(evidence) => Ok(evidence.into_pyobject(py)?.unbind().into_any()),
    }
}

/// Whether this run may not spend another turn on the pointer refusal.
///
/// The bound is on the run and never resets. Its neighbour, the read-back
/// gate, resets on a productive read because there "productive" is a fact: the
/// file was opened or it was not. Here there is no such fact — the pointer
/// test IS the definition of progress, and while it still says "pointer" the
/// mechanism has by its own reading achieved nothing. A counter that reset on
/// partial progress would let a model growing its filing notice by fifty
/// characters a turn hold the budget open indefinitely: an unbounded loop
/// reached by a strictly improving sequence, which is worse than the failure
/// being repaired.
///
/// A budget of zero makes this true from the start, switching the refusal off
/// while leaving the plain length floor untouched.
#[pyfunction]
#[pyo3(name = "_pointer_answer_repair_budget_spent")]
fn pointer_answer_repair_budget_spent(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let attempts: i64 = engine.getattr("_pointer_answer_repair_attempts")?.extract()?;
    Ok(attempts >= rc_snapshot(&engine)?.finalize_prose_gate_pointer_max_repair_attempts)
}

/// Spend one of the pointer refusal's attempts, and say how many are gone.
///
/// Charged when a repair turn is actually injected and never otherwise, so a
/// turn the refusal wanted and could not take costs nothing.
///
/// A repair that partly works consumes an attempt like any other. What is
/// bounded is the number of times the runtime asks, not the number of times it
/// is refused, and the cost being bounded is paid on asking: a whole answer
/// regenerated on to the context the next one is written from. Nothing is lost
/// by that, because partial progress is banked where it counts — the answer
/// window covers everything since the last real work, so a second reply
/// accumulates on to the first and a model adding real substance each turn
/// climbs out of the refusal on its own, budget unspent. The run that burns
/// every attempt is the run that added nothing.
#[pyfunction]
#[pyo3(name = "_charge_pointer_answer_repair")]
fn charge_pointer_answer_repair(engine: Bound<'_, PyAny>) -> PyResult<i64> {
    let charged: i64 = engine
        .getattr("_pointer_answer_repair_attempts")?
        .extract::<i64>()?
        + 1;
    engine.setattr("_pointer_answer_repair_attempts", charged)?;
    Ok(charged)
}

/// Say, once, that a run is finishing on an answer the refusal rejected.
///
/// Called where the gate declined to fire, so it reports the outcome rather
/// than predicting it: arriving here with the budget spent AND the evidence
/// still standing means the last repair did not work either and the reader is
/// about to receive a filing notice. That is what an operator needs in order
/// to decide whether the budget is too small or the mechanism is not worth its
/// turns, and it is exactly what a line written at charge time could not carry
/// — at that moment the last attempt has not been answered yet.
///
/// A run that spent every attempt and then succeeded ends silent here, because
/// the evidence is gone; only the failure speaks. The latch keeps it to one
/// line per run.
#[pyfunction]
#[pyo3(name = "_release_pointer_answer_repair")]
fn release_pointer_answer_repair(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<()> {
    let attempts: i64 = engine.getattr("_pointer_answer_repair_attempts")?.extract()?;
    if attempts == 0 {
        return Ok(());
    }
    if engine.getattr("_pointer_answer_repair_released")?.is_truthy()? {
        return Ok(());
    }
    if !pointer_answer_repair_budget_spent(engine.clone())? {
        return Ok(());
    }
    let evidence = pointer_answer_evidence(py, engine.clone())?;
    let evidence = evidence.bind(py);
    if evidence.is_none() {
        return Ok(());
    }
    let path: String = evidence.get_item(0)?.extract()?;
    let answer_chars: i64 = evidence.get_item(1)?.extract()?;
    let written_chars: i64 = evidence.get_item(2)?.extract()?;
    engine.setattr("_pointer_answer_repair_released", true)?;
    let rc = rc_snapshot(&engine)?;
    warn(
        py,
        &format!(
            "DIAG query.finalize_prose_gate.pointer_answer_budget_spent run={} tenant={} turn={} attempts={attempts}/{} answer_chars={answer_chars} written_chars={written_chars} path={path}",
            run_id_of(&engine)?,
            cfg(&engine)?.getattr("tenant_id")?.str()?,
            turn_id_of(&engine)?,
            rc.finalize_prose_gate_pointer_max_repair_attempts,
        ),
    )
}

/// Whether the terminal tool carries the reader's answer in its own arguments.
///
/// The prose gate must fire only for a BACKGROUND terminal — one that does not
/// carry the answer, so the answer can only be the model's prose. A
/// message-carrying terminal legitimately answers through its arguments and
/// emits no prose, and refusing it would withhold a valid answer.
///
/// Fails safe: a schema this runtime cannot read is exempt, whether because
/// there is no registry, the tool belongs to a backend above, or the
/// parameters cannot be reached. Only a tool that resolves AND declares none
/// of the answer-carrying names is treated as a background gate.
#[pyfunction]
#[pyo3(name = "_terminal_tool_carries_answer_field")]
fn terminal_tool_carries_answer_field(
    engine: Bound<'_, PyAny>,
    terminal_tool: &str,
) -> PyResult<bool> {
    let Ok(registry) = engine.getattr("tools") else {
        return Ok(true);
    };
    let Ok(getter) = registry.getattr("get") else {
        return Ok(true);
    };
    let Ok(tool) = getter.call1((terminal_tool,)) else {
        return Ok(true);
    };
    if tool.is_none() {
        return Ok(true);
    }
    let properties = tool
        .getattr("definition")
        .and_then(|definition| definition.getattr("parameters"))
        .and_then(|params| params.getattr("properties"));
    let Ok(properties) = properties else {
        return Ok(true);
    };
    for name in TERMINAL_TOOL_ANSWER_ARG_NAMES {
        if properties.contains(name).unwrap_or(false) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether this run's visible text on the terminal-only turn is narration.
///
/// The nudge always fires, because the write-first recovery depends on it: a
/// run that said it created a file and called nothing must still be pushed
/// into the write and the seal. The cost is that a weak model, on that turn,
/// narrates what it is about to do beside the terminal call, and that
/// narration streams to the reader and is stored.
///
/// So the text of that ONE turn is suppressed and its calls are not: the write
/// still happens and the terminal call still carries its payload. Suppressed
/// only when the terminal tool is a background gate — a message-carrying one
/// answers through its arguments and its visible text IS the answer — and only
/// when a substantive answer already exists after the latest real work. Where
/// no prior answer exists this turn's text IS the answer and must stay.
#[pyfunction]
#[pyo3(name = "_suppress_terminal_only_meta_text")]
fn suppress_terminal_only_meta_text(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    if !engine
        .getattr("_terminal_only_active")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false)
    {
        return Ok(false);
    }
    let Some(terminal_tool) = expected_terminal_tool(&engine)? else {
        return Ok(false);
    };
    if terminal_tool_carries_answer_field(engine.clone(), &terminal_tool)? {
        return Ok(false);
    }
    let rc = rc_snapshot(&engine)?;
    Ok(loop_decisions::has_visible_assistant_prose_after_work(
        &history_messages(&engine)?,
        &terminal_tool,
        rc.finalize_prose_gate_min_chars,
    ))
}

/// The output budget the final turn is guaranteed.
#[pyfunction]
#[pyo3(name = "_apply_terminal_synthesis_output_reserve")]
fn apply_terminal_synthesis_output_reserve(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    max_output_tokens: i64,
    output_cap: i64,
) -> PyResult<i64> {
    let latched = engine
        .getattr("_terminal_only_active")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false);
    let final_turn = latched || terminal_deadline_reached(py, engine.clone())?;
    Ok(loop_decisions::apply_terminal_synthesis_output_reserve(
        &rc_snapshot(&engine)?,
        max_output_tokens,
        output_cap,
        final_turn,
    ))
}

/// The body of the nudge toward the run's terminal tool.
#[pyfunction]
#[pyo3(name = "_resolved_terminal_tool_nudge_text")]
fn resolved_terminal_tool_nudge_text(engine: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(loop_decisions::resolved_terminal_tool_nudge_text(
        &rc_snapshot(&engine)?,
        expected_terminal_tool(&engine)?.as_deref(),
        history_has_file_write_result(engine.clone())?,
    ))
}

/// Append the contract-repair nudge and arm the terminal-only latch.
///
/// The latch stands for the rest of the run and is implicitly lifted when a
/// terminal result appears, which is the predicate the dispatch consults.
#[pyfunction]
#[pyo3(name = "_append_terminal_tool_nudge")]
fn append_terminal_tool_nudge(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<()> {
    let text = resolved_terminal_tool_nudge_text(engine.clone())?;
    append_synthetic_turn(
        py,
        &engine,
        MessageRole::User,
        &text,
        SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE,
    )?;
    engine.setattr("_terminal_only_active", true)?;
    Ok(())
}

/// Append one of the runtime's own turns, marked as its own words.
fn append_synthetic_turn(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    role: MessageRole,
    text: &str,
    recovery: &str,
) -> PyResult<()> {
    let mut metadata: IndexMap<String, Value> = IndexMap::new();
    metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_string(),
        Value::from(recovery),
    );
    let turn = Message {
        role,
        content_blocks: vec![ContentBlock::text_block(text)],
        reasoning_content: None,
        created_at: utc_now(),
        metadata,
    };
    engine
        .getattr("history")?
        .call_method1("append", (message_to_py(py, turn)?,))?;
    Ok(())
}

/// Append the one bounded repair turn the plain-stop answer floor grants.
///
/// The same synthetic turn the dispatch refusal appends, carrying the same
/// mark, so every reader that already strips the runtime's own scaffolding
/// keeps doing so unchanged. No failed result precedes it here: the terminal
/// path has a refused dispatch to answer for, and this path has nothing to
/// refuse — the model stopped of its own accord.
#[pyfunction]
#[pyo3(name = "_append_answer_floor_repair_turn")]
fn append_answer_floor_repair_turn(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<()> {
    let text = rc_snapshot(&engine)?.finalize_prose_gate_repair_text;
    append_synthetic_turn(
        py,
        &engine,
        MessageRole::User,
        &text,
        SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    )
}

/// Whether the prose gate should refuse this terminal dispatch.
///
/// Only when the gate is on, the call IS the declared terminal tool, whichever
/// of the two tests it answers to still has budget, the terminal tool is a
/// background gate, and either the run has no substantive prose after its
/// latest real work — a payload-only terminal — or that prose is principally a
/// pointer to a file the reader cannot open.
///
/// Two bounds and not one, because the two failures differ: a model shown a
/// payload-only terminal and told to write prose either does or does not, and
/// a second refusal has nothing new to say, while the pointer refusal was
/// measured against a model that answers the correction with a second filing
/// notice, where one attempt detects the failure without repairing it.
#[pyfunction]
#[pyo3(name = "_finalize_prose_gate_applies")]
fn finalize_prose_gate_applies(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<bool> {
    let rc = rc_snapshot(&engine)?;
    if !rc.finalize_prose_gate_enabled {
        return Ok(false);
    }
    let Some(terminal_tool) = expected_terminal_tool(&engine)? else {
        return Ok(false);
    };
    let name: String = tool_call.getattr("name")?.extract()?;
    if name != terminal_tool {
        return Ok(false);
    }
    if terminal_tool_carries_answer_field(engine.clone(), &terminal_tool)? {
        return Ok(false);
    }
    let history = history_messages(&engine)?;
    if loop_decisions::has_visible_assistant_prose_after_work(
        &history,
        &terminal_tool,
        rc.finalize_prose_gate_min_chars,
    ) {
        if pointer_answer_repair_budget_spent(engine.clone())? {
            return Ok(false);
        }
        return Ok(!pointer_answer_evidence(py, engine)?.bind(py).is_none());
    }
    Ok(!engine
        .getattr("_finalize_prose_gate_used")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false))
}

/// Whether a run that stopped on its own still owes the reader an answer.
#[pyfunction]
#[pyo3(name = "_plain_stop_answer_floor_applies")]
fn plain_stop_answer_floor_applies(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let rc = rc_snapshot(&engine)?;
    if !rc.finalize_prose_gate_enabled {
        return Ok(false);
    }
    let history = history_messages(&engine)?;
    if !loop_decisions::run_has_final_answer(
        history.iter().filter(|m| loop_decisions::is_this_run_model_turn(m)),
    ) {
        return Ok(false);
    }
    let terminal_tool = expected_terminal_tool(&engine)?;
    if let Some(terminal_tool) = terminal_tool.as_deref()
        && loop_decisions::history_has_terminal_tool_result(&history, Some(terminal_tool))
        && terminal_tool_carries_answer_field(engine.clone(), terminal_tool)?
    {
        return Ok(false);
    }
    let named = terminal_tool.clone().unwrap_or_default();
    if !run_did_non_terminal_work(engine.clone(), &named)? {
        return Ok(false);
    }
    if loop_decisions::has_visible_assistant_prose_after_work(
        &history,
        &named,
        rc.finalize_prose_gate_min_chars,
    ) {
        if pointer_answer_repair_budget_spent(engine.clone())? {
            return Ok(false);
        }
        return Ok(!pointer_answer_evidence(py, engine)?.bind(py).is_none());
    }
    Ok(!engine
        .getattr("_finalize_prose_gate_used")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false))
}

/// Whether a transient stream failure must not fail a run that already answered.
#[pyfunction]
#[pyo3(name = "_preserve_completed_answer_on_stream_error")]
fn preserve_completed_answer_on_stream_error(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let rc = rc_snapshot(&engine)?;
    if !rc.preserve_completed_answer_on_stream_error {
        return Ok(false);
    }
    Ok(loop_decisions::has_visible_assistant_prose_after_work(
        &history_messages(&engine)?,
        &expected_terminal_tool(&engine)?.unwrap_or_default(),
        rc.finalize_prose_gate_min_chars,
    ))
}

/// End a run on the answer it already delivered.
#[pyfunction]
#[pyo3(name = "_complete_run_on_preserved_answer")]
#[pyo3(signature = (engine, *, reason))]
fn complete_run_on_preserved_answer(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    reason: &str,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let reason = reason.to_string();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let (change, stop) = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
            let engine = held.bind(py);
            let from_state = engine.getattr("state")?;
            let change = emit_state_change(
                py,
                engine.clone(),
                from_state.clone(),
                from_state,
                &reason,
            )?;
            let tokens = py_to_value(tokens_used_payload(py, engine.clone())?.bind(py))?;
            let hit_rate: f64 = engine
                .getattr("total_usage")?
                .call_method0("this_turn_cache_hit_rate")?
                .extract()?;
            let stop = event(
                py,
                EventType::MessageStop,
                &run_id_of(engine)?,
                payload(vec![
                    ("turn_id", Value::from(turn_id_of(engine)?)),
                    ("stop_reason", Value::from("end_turn")),
                    ("tokens_used", tokens),
                    (
                        "cache_hit_rate",
                        serde_json::Number::from_f64(hit_rate)
                            .map(Value::Number)
                            .unwrap_or(Value::Null),
                    ),
                ]),
            )?;
            Ok((change, stop))
        })?;
        emit(&driven_shared, change).await?;
        emit(&driven_shared, stop).await?;
        Python::attach(|py| {
            let completed = loop_state(py, "COMPLETED")?;
            held.bind(py)
                .call_method1("transition_to", (completed.bind(py),))?;
            Ok(())
        })
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Append a valid pair to re-drive a turn that ended on nothing at all.
#[pyfunction]
#[pyo3(name = "_append_empty_completion_redrive_nudge")]
fn append_empty_completion_redrive_nudge(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<()> {
    let rc = rc_snapshot(&engine)?;
    append_synthetic_turn(
        py,
        &engine,
        MessageRole::Assistant,
        &rc.post_tool_empty_nudge_assistant_text,
        SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE,
    )?;
    append_synthetic_turn(
        py,
        &engine,
        MessageRole::User,
        &rc.continue_prompt_text,
        SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE,
    )
}

/// End a run whose turn produced nothing at all and which never answered.
fn emit_failed_terminal(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    reason: &'static str,
    message: String,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let envelopes = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
            let engine = held.bind(py);
            // Pair any orphaned call before the failed transition, so a
            // resumed record never carries a dangling one.
            pair_dangling_calls(py, engine)?;
            let from_state = engine.getattr("state")?;
            let failed = loop_state(py, "FAILED")?;
            engine.call_method1("transition_to", (failed.bind(py),))?;
            let change =
                emit_state_change(py, engine.clone(), from_state, failed.bind(py).clone(), reason)?;
            let error = event(
                py,
                EventType::Error,
                &run_id_of(engine)?,
                payload(vec![
                    ("kind", Value::from(reason)),
                    ("message", Value::from(message.clone())),
                ]),
            )?;
            let stop = event(
                py,
                EventType::MessageStop,
                &run_id_of(engine)?,
                payload(vec![
                    ("turn_id", Value::from(turn_id_of(engine)?)),
                    ("stop_reason", Value::from("error")),
                ]),
            )?;
            Ok(vec![change, error, stop])
        })?;
        for envelope in envelopes {
            emit(&driven_shared, envelope).await?;
        }
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// End a run whose turn produced nothing at all and which never answered.
#[pyfunction]
#[pyo3(name = "_emit_empty_completion_terminal")]
fn emit_empty_completion_terminal(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    emit_failed_terminal(
        py,
        engine,
        "no_answer_empty_completion",
        "assistant ended the turn with no visible answer, no tool call and no reasoning, and the run produced no answer"
            .to_string(),
    )
}

/// End a run that never satisfied an obligation it was given.
#[pyfunction]
#[pyo3(name = "_emit_tool_precondition_terminal")]
fn emit_tool_precondition_terminal(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let message: String = py
        .import("protocore.runtime.run_tool_preconditions")?
        .call_method1("failure_message", (&engine,))?
        .extract()?;
    emit_failed_terminal(py, engine, "tool_precondition_unsatisfied", message)
}

/// The real paths a run banked, for a backstop answer to cite.
#[pyfunction]
#[pyo3(name = "_observed_ref_ledger_refs")]
fn observed_ref_ledger_refs(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let empty = PyList::empty(py);
    let Some(bag) = helper_bag(&engine) else {
        return Ok(empty.into_any().unbind());
    };
    let read_names = |key: &str| -> PyResult<Vec<String>> {
        let Some(bucket) = bag.get_item(key)? else {
            return Ok(Vec::new());
        };
        // Only a collection of text counts; anything else is no ledger at all.
        if !(bucket.is_instance_of::<pyo3::types::PySet>()
            || bucket.is_instance_of::<pyo3::types::PyFrozenSet>()
            || bucket.is_instance_of::<PyList>()
            || bucket.is_instance_of::<PyTuple>())
        {
            return Ok(Vec::new());
        }
        let mut out: Vec<String> = Vec::new();
        for item in bucket.try_iter()? {
            if let Ok(text) = item?.extract::<String>() {
                out.push(text);
            }
        }
        Ok(out)
    };
    let content_read = read_names(loop_decisions::CONTENT_READ_LEDGER_HELPER_KEY)?;
    let path_observed = read_names(loop_decisions::OBSERVED_REF_LEDGER_HELPER_KEY)?;
    Ok(
        PyList::new(py, loop_decisions::observed_ref_refs(&content_read, &path_observed))?
            .into_any()
            .unbind(),
    )
}

/// How much the per-run observed-reference ledger holds, if it can be seen.
///
/// Reports that it cannot be seen rather than reporting nothing, so a record
/// does not read as "the run observed none" when the truth is "this cannot be
/// answered cheaply from here".
#[pyfunction]
#[pyo3(name = "_observed_ref_ledger_size")]
fn observed_ref_ledger_size(engine: Bound<'_, PyAny>) -> PyResult<i64> {
    let Some(bag) = helper_bag(&engine) else {
        return Ok(loop_decisions::HEARTBEAT_OBSERVED_UNAVAILABLE);
    };
    let Some(bucket) = bag.get_item(loop_decisions::OBSERVED_REF_LEDGER_HELPER_KEY)? else {
        return Ok(loop_decisions::HEARTBEAT_OBSERVED_UNAVAILABLE);
    };
    match bucket.len() {
        Ok(size) => Ok(size as i64),
        Err(_) => Ok(loop_decisions::HEARTBEAT_OBSERVED_UNAVAILABLE),
    }
}

// ---------------------------------------------------------------------------
// the same questions, asked of an engine
// ---------------------------------------------------------------------------

/// Whether THIS run has already produced a substantive visible answer.
#[pyfunction]
#[pyo3(name = "run_has_final_answer")]
fn run_has_final_answer(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    let history = history_messages(&engine)?;
    Ok(loop_decisions::run_has_final_answer(
        history
            .iter()
            .filter(|m| loop_decisions::is_this_run_model_turn(m)),
    ))
}

/// The messages that belong to THIS run, in transcript order.
#[pyfunction]
#[pyo3(name = "_this_run_messages")]
fn this_run_messages(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let out = PyList::empty(py);
    for item in engine.getattr("history")?.try_iter()? {
        let item = item?;
        if loop_decisions::is_this_run_message(&message_from_py(&item)?) {
            out.append(item)?;
        }
    }
    Ok(out.into_any().unbind())
}

/// The assistant turns carrying THIS run's model's own words.
#[pyfunction]
#[pyo3(name = "_this_run_model_turns")]
fn this_run_model_turns(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let out = PyList::empty(py);
    for item in engine.getattr("history")?.try_iter()? {
        let item = item?;
        if loop_decisions::is_this_run_model_turn(&message_from_py(&item)?) {
            out.append(item)?;
        }
    }
    Ok(out.into_any().unbind())
}

/// Whether the run already has substantive prose AFTER its latest real work.
#[pyfunction]
#[pyo3(name = "_has_visible_assistant_prose_after_work")]
fn has_visible_assistant_prose_after_work(
    engine: Bound<'_, PyAny>,
    terminal_tool: &str,
    min_chars: i64,
) -> PyResult<bool> {
    Ok(loop_decisions::has_visible_assistant_prose_after_work(
        &history_messages(&engine)?,
        terminal_tool,
        min_chars,
    ))
}

/// The visible prose this run delivered as its answer, joined.
#[pyfunction]
#[pyo3(name = "_visible_answer_after_work")]
fn visible_answer_after_work(engine: Bound<'_, PyAny>, terminal_tool: &str) -> PyResult<String> {
    Ok(loop_decisions::visible_answer_after_work(
        &history_messages(&engine)?,
        terminal_tool,
    ))
}

/// The tool whose call carries `tool_call_id`.
#[pyfunction]
#[pyo3(name = "_tool_name_for_call_id")]
fn tool_name_for_call_id(
    engine: Bound<'_, PyAny>,
    tool_call_id: &str,
) -> PyResult<Option<String>> {
    Ok(loop_decisions::tool_name_for_call_id(
        &history_messages(&engine)?,
        tool_call_id,
    ))
}

/// Whether the transcript already carries a result for this call.
#[pyfunction]
#[pyo3(name = "_history_has_tool_result")]
fn history_has_tool_result(engine: Bound<'_, PyAny>, tool_call_id: &str) -> PyResult<bool> {
    Ok(loop_decisions::history_has_tool_result(
        &history_messages(&engine)?,
        tool_call_id,
    ))
}

/// What the model reads when the wind-down refuses a non-terminal call.
#[pyfunction]
#[pyo3(name = "_terminal_only_error_message")]
fn terminal_only_error_message(
    engine: Bound<'_, PyAny>,
    blocked_tool_name: &str,
) -> PyResult<String> {
    Ok(loop_decisions::terminal_only_error_message(
        expected_terminal_tool(&engine)?.as_deref(),
        blocked_tool_name,
    ))
}

/// Whether this run's assistant text may be split at its leading narration.
#[pyfunction]
#[pyo3(name = "_answer_narration_split_active")]
fn answer_narration_split_active(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(loop_decisions::answer_narration_split_active(
        &rc_snapshot(&engine)?,
        engine.getattr("_run_delegated")?.is_truthy()?,
    ))
}

/// Split text into leading narration and answer, once that is knowable.
#[pyfunction]
#[pyo3(name = "_settled_narration_split")]
#[pyo3(signature = (engine, text, *, complete))]
fn settled_narration_split(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    text: &str,
    complete: bool,
) -> PyResult<Py<PyAny>> {
    match loop_decisions::settled_narration_split(&rc_snapshot(&engine)?, text, complete) {
        None => Ok(py.None()),
        Some(split) => Ok(split.into_pyobject(py)?.unbind().into_any()),
    }
}

/// Whether this call guarantees the run has another turn to come.
#[pyfunction]
#[pyo3(name = "_tool_call_continues_run")]
fn tool_call_continues_run(
    engine: Bound<'_, PyAny>,
    tool_name: Option<String>,
) -> PyResult<bool> {
    Ok(loop_decisions::tool_call_continues_run(
        expected_terminal_tool(&engine)?.as_deref(),
        tool_name.as_deref(),
    ))
}

/// How long to wait before the `attempt`-th retry of a transient failure.
#[pyfunction]
#[pyo3(name = "_transient_retry_backoff_seconds")]
fn transient_retry_backoff_seconds(
    rc: Bound<'_, PyAny>,
    attempt: i64,
    exc: Bound<'_, PyAny>,
) -> PyResult<f64> {
    let stated = exc
        .getattr("classified")
        .ok()
        .filter(|value| !value.is_none())
        .and_then(|classified| classified.getattr("retry_after_seconds").ok())
        .and_then(|value| value.extract::<f64>().ok());
    Ok(loop_decisions::transient_retry_backoff_seconds(
        &snapshot_from_py(&rc)?,
        attempt,
        stated,
    ))
}

/// The tool-result content, with a finalize hint when the tool gave up.
#[pyfunction]
#[pyo3(name = "_tool_result_content_with_finalization_hint")]
fn tool_result_content_with_finalization_hint(outcome: Bound<'_, PyAny>) -> PyResult<String> {
    let content: String = outcome.getattr("content")?.extract()?;
    let metadata = outcome.getattr("metadata")?;
    let carried: IndexMap<String, Value> = match py_to_value(&metadata)? {
        Value::Object(map) => map.into_iter().collect(),
        _ => IndexMap::new(),
    };
    Ok(loop_decisions::tool_result_content_with_finalization_hint(
        &content, &carried,
    ))
}

/// A copy of the terminal call's arguments that a record can hold.
///
/// Stored on the run's preserved draft so it survives a resume elsewhere.
#[pyfunction]
#[pyo3(name = "_terminal_candidate_snapshot_args")]
fn terminal_candidate_snapshot_args(
    py: Python<'_>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let out = PyDict::new(py);
    let Ok(arguments) = tool_call.getattr("arguments") else {
        return Ok(out.into_any().unbind());
    };
    let Ok(mapping) = arguments.cast::<PyDict>() else {
        return Ok(out.into_any().unbind());
    };
    for (key, value) in mapping.iter() {
        out.set_item(key, value)?;
    }
    Ok(out.into_any().unbind())
}

/// Merge the run's own metadata envelope onto `metadata`, in place.
#[pyfunction]
#[pyo3(name = "_merge_run_metadata_into")]
fn merge_run_metadata_into(
    metadata: Bound<'_, PyDict>,
    helpers: Bound<'_, PyAny>,
) -> PyResult<()> {
    let Ok(bag) = helpers.cast::<PyDict>() else {
        return Ok(());
    };
    let Some(envelope) = bag.get_item("run_metadata")? else {
        return Ok(());
    };
    let Ok(envelope) = envelope.cast::<PyDict>() else {
        return Ok(());
    };
    for (key, value) in envelope.iter() {
        let name: String = key.extract()?;
        if loop_decisions::is_runtime_internal_metadata_key(&name) {
            continue;
        }
        metadata.set_item(key, value)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// what a delegation may still spend
// ---------------------------------------------------------------------------

/// The concurrency budget this fan-out subtree shares, minting it if absent.
///
/// Minted at the first parallel fan-out and shared by reference from there
/// down. A bag that is not a mutable mapping gets one that bounds only this
/// caller, which is better than no bound and cannot be mistaken for a
/// tree-wide one because nothing else can reach it.
#[pyfunction]
#[pyo3(name = "_resolve_subagent_tree_budget")]
fn resolve_subagent_tree_budget(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let cap = rc_snapshot(&engine)?.max_concurrent_subagents_per_tree;
    let budget_cls = py
        .import("protocore.runtime.subagent_budget")?
        .getattr("SubagentTreeBudget")?;
    let Some(bag) = helper_bag(&engine) else {
        return Ok(budget_cls.call1((cap,))?.unbind());
    };
    if let Some(existing) = bag.get_item(HELPER_SUBAGENT_TREE_BUDGET_KEY)?
        && existing.is_instance(&budget_cls)?
    {
        return Ok(existing.unbind());
    }
    let budget = budget_cls.call1((cap,))?;
    bag.set_item(HELPER_SUBAGENT_TREE_BUDGET_KEY, &budget)?;
    Ok(budget.unbind())
}

/// The tree's cumulative work ledger, minting it in the bag if absent.
#[pyfunction]
#[pyo3(name = "_resolve_run_work_ledger")]
fn resolve_run_work_ledger(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let helpers = engine
        .getattr("_helpers")
        .map(Bound::unbind)
        .unwrap_or_else(|_| py.None());
    Ok(py
        .import("protocore.runtime.run_work_budget")?
        .call_method1(
            "resolve_run_work_ledger",
            (helpers.bind(py), rc_of(&engine)?),
        )?
        .unbind())
}

/// Charge one call's tokens against the whole tree's total.
#[pyfunction]
#[pyo3(name = "_charge_run_work_tokens")]
#[pyo3(signature = (engine, *, input_tokens, output_tokens))]
fn charge_run_work_tokens(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    input_tokens: i64,
    output_tokens: i64,
) -> PyResult<()> {
    let ledger = resolve_run_work_ledger(py, engine)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("input_tokens", input_tokens)?;
    kwargs.set_item("output_tokens", output_tokens)?;
    ledger
        .bind(py)
        .call_method("charge_tokens", (), Some(&kwargs))?;
    Ok(())
}

/// The tree slot this child is holding, if it holds one.
#[pyfunction]
#[pyo3(name = "_resolve_subagent_tree_permit")]
fn resolve_subagent_tree_permit(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let Some(bag) = helper_bag(&engine) else {
        return Ok(py.None());
    };
    let Some(permit) = bag.get_item(HELPER_SUBAGENT_TREE_PERMIT_KEY)? else {
        return Ok(py.None());
    };
    let permit_cls = py
        .import("protocore.runtime.subagent_budget")?
        .getattr("SubagentTreePermit")?;
    if !permit.is_instance(&permit_cls)? {
        return Ok(py.None());
    }
    Ok(permit.unbind())
}

/// What the model is told when the tree's work budget refuses a delegation.
///
/// Says the budget is cumulative and does not refill, because a model told
/// only that a call failed retries it. Nothing when the call is not a
/// delegation or the budget still has room.
#[pyfunction]
#[pyo3(name = "_run_work_delegation_refusal")]
fn run_work_delegation_refusal(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let nothing = || -> PyResult<Py<PyAny>> {
        Ok(("".to_string(), "".to_string())
            .into_pyobject(py)?
            .unbind()
            .into_any())
    };
    if !tool_is_delegation(engine.clone(), tool_call)? {
        return nothing();
    }
    let ledger = resolve_run_work_ledger(py, engine)?;
    let ledger = ledger.bind(py);
    let reason: String = ledger
        .call_method0("delegation_refusal_reason")?
        .extract()?;
    if reason.is_empty() {
        return nothing();
    }
    let spent: String = ledger.call_method0("spent_summary")?.extract()?;
    let message = format!(
        "Delegation budget exhausted ({reason}: {spent}). This budget is cumulative over the whole run and does NOT refill — no further delegation will be accepted, now or on any later turn, and retrying this call will fail identically. Any subagents already running will still return. Finalize your answer now from the results you already have; if something is missing, say what is missing rather than delegating again."
    );
    Ok((message, reason).into_pyobject(py)?.unbind().into_any())
}

/// Build a failed result and its envelope, without dispatching anything.
fn refusal_dispatch(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    message: &str,
    metadata: Bound<'_, PyDict>,
) -> PyResult<Py<PyAny>> {
    let call_id: String = tool_call.getattr("id")?.extract()?;
    let mut error = Map::new();
    error.insert("kind".to_string(), Value::from("execution"));
    error.insert("message".to_string(), Value::from(message));
    let mut block = Map::new();
    block.insert("type".to_string(), Value::from("text"));
    block.insert("text".to_string(), Value::from(message));
    let envelope = event(
        py,
        EventType::ToolResult,
        &run_id_of(engine)?,
        payload(vec![
            ("tool_call_id", Value::from(call_id)),
            ("success", Value::Bool(false)),
            ("error", Value::Object(error)),
            ("content_blocks", Value::Array(vec![Value::Object(block)])),
        ]),
    )?;
    let dispatch = py.import("protocore.runtime.tool_dispatch")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("tool_call", tool_call)?;
    kwargs.set_item("success", false)?;
    kwargs.set_item("content", message)?;
    kwargs.set_item("is_error", true)?;
    kwargs.set_item(
        "error_kind",
        dispatch.getattr("DispatchErrorKind")?.getattr("execution")?,
    )?;
    kwargs.set_item("metadata", metadata)?;
    let outcome = dispatch
        .getattr("DispatchOutcome")?
        .call((), Some(&kwargs))?;
    Ok((PyList::new(py, [envelope])?, outcome)
        .into_pyobject(py)?
        .unbind()
        .into_any())
}

/// The refusal a spent work budget answers a delegation with.
#[pyfunction]
#[pyo3(name = "_run_work_refusal_dispatch")]
fn run_work_refusal_dispatch(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    message: &str,
    reason: &str,
) -> PyResult<Py<PyAny>> {
    let structured = PyDict::new(py);
    structured.set_item(STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY, true)?;
    structured.set_item(STRUCTURED_ERROR_REASON_KEY, reason)?;
    let metadata = PyDict::new(py);
    metadata.set_item(DISPATCH_STRUCTURED_ERROR_METADATA_KEY, structured)?;
    refusal_dispatch(py, &engine, &tool_call, message, metadata)
}

/// The failed result a delegation that raised is answered with.
#[pyfunction]
#[pyo3(name = "_synthesize_delegation_error_result")]
fn synthesize_delegation_error_result(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    exc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let kind: String = exc.get_type().name()?.extract()?;
    let detail: String = exc.str()?.extract::<String>()?.trim().to_string();
    let mut message = format!("subagent dispatch failed: {kind}");
    if !detail.is_empty() {
        let clipped: String = detail.chars().take(500).collect();
        message = format!("{message}: {clipped}");
    }
    refusal_dispatch(py, &engine, &tool_call, &message, PyDict::new(py))
}

// ---------------------------------------------------------------------------
// the state a parallel batch has to replay in transcript order
// ---------------------------------------------------------------------------

/// The helper-bag keys whose meaning is "in transcript order".
///
/// A parallel batch runs its calls together and reports them in the order the
/// model asked for, so the state these keys hold has to be taken before the
/// batch and replayed against it afterwards. A new key with that meaning
/// belongs here; kept as its own list so a change to the dispatcher's keys is
/// caught by the replay tests rather than quietly producing wrong streaks.
const DISPATCHER_HELPER_KEYS_TO_SNAPSHOT: [&str; 5] = [
    "tool_dispatch.consecutive_error_state",
    "tool_dispatch.sandbox_down_streak",
    "tool_dispatch.sandbox_down_injection_pending",
    "tool_dispatch.string_type_streak",
    "tool_preconditions.satisfied",
];

/// Copy one helper-bag value, refusing to walk past the depth bound.
///
/// The bag holds tool-supplied state — a tool decides what it writes there and
/// the model decides what the tool is called with — so its depth is not a
/// property this module controls. Naming the condition keeps it out of the
/// generic recursion failure, which reaches the loop with nothing said about
/// where it came from.
fn deep_copy_helper_value(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    max_depth: i64,
    depth: i64,
) -> PyResult<Py<PyAny>> {
    if depth > max_depth {
        return Err(helper_state_too_deep(py, max_depth));
    }
    if let Ok(mapping) = value.cast::<PyDict>() {
        let out = PyDict::new(py);
        for (key, item) in mapping.iter() {
            out.set_item(key, deep_copy_helper_value(py, &item, max_depth, depth + 1)?)?;
        }
        return Ok(out.into_any().unbind());
    }
    if let Ok(items) = value.cast::<PyList>() {
        let out = PyList::empty(py);
        for item in items.iter() {
            out.append(deep_copy_helper_value(py, &item, max_depth, depth + 1)?)?;
        }
        return Ok(out.into_any().unbind());
    }
    if value.is_instance_of::<pyo3::types::PySet>() {
        return Ok(pyo3::types::PySet::new(py, value.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
            .into_any()
            .unbind());
    }
    if let Ok(items) = value.cast::<PyTuple>() {
        let mut copied: Vec<Py<PyAny>> = Vec::new();
        for item in items.iter() {
            copied.push(deep_copy_helper_value(py, &item, max_depth, depth + 1)?);
        }
        return Ok(PyTuple::new(py, copied)?.into_any().unbind());
    }
    Ok(value.clone().unbind())
}

/// The refusal a bag value nested too deep to copy is answered with.
///
/// Named rather than left as the generic recursion failure, which reaches the
/// loop with nothing said about where it came from and is then reported as a
/// provider failure.
fn helper_state_too_deep(py: Python<'_>, max_depth: i64) -> PyErr {
    let message = format!(
        "helper-bag value nests deeper than {max_depth} levels — refusing to copy it for the parallel-dispatch snapshot"
    );
    let _ = py;
    HelperStateTooDeep::new_err(message)
}

/// Copy one helper-bag value, refusing to walk past the depth bound.
#[pyfunction]
#[pyo3(name = "_deep_copy_helper_value")]
#[pyo3(signature = (value, *, max_depth=None))]
fn deep_copy_helper_value_py(
    py: Python<'_>,
    value: Bound<'_, PyAny>,
    max_depth: Option<i64>,
) -> PyResult<Py<PyAny>> {
    let bound = max_depth.unwrap_or(protocore::constants::MAX_DATA_NESTING_DEPTH as i64);
    deep_copy_helper_value(py, &value, bound, 0)
}

/// Take the transcript-order state before a batch runs.
///
/// Deep-copied, because the values are mutable: a shallow copy would alias the
/// same nested object and a parallel mutation would leak into what was meant
/// to be a record of the state before it.
#[pyfunction]
#[pyo3(name = "_snapshot_dispatcher_helper_state")]
fn snapshot_dispatcher_helper_state(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let out = PyDict::new(py);
    let Some(bag) = helper_bag(&engine) else {
        return Ok(out.into_any().unbind());
    };
    let max_depth = rc_snapshot(&engine)?.max_data_nesting_depth;
    for key in DISPATCHER_HELPER_KEYS_TO_SNAPSHOT {
        if let Some(value) = bag.get_item(key)? {
            out.set_item(key, deep_copy_helper_value(py, &value, max_depth, 0)?)?;
        }
    }
    Ok(out.into_any().unbind())
}

/// Put the transcript-order state back as it was before the batch.
#[pyfunction]
#[pyo3(name = "_restore_dispatcher_helper_state")]
fn restore_dispatcher_helper_state(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    snapshot: Bound<'_, PyAny>,
) -> PyResult<()> {
    let Some(bag) = helper_bag(&engine) else {
        return Ok(());
    };
    let max_depth = rc_snapshot(&engine)?.max_data_nesting_depth;
    for key in DISPATCHER_HELPER_KEYS_TO_SNAPSHOT {
        match snapshot.get_item(key) {
            Ok(value) => {
                bag.set_item(key, deep_copy_helper_value(py, &value, max_depth, 0)?)?;
            }
            Err(_) => {
                let _ = bag.del_item(key);
            }
        }
    }
    Ok(())
}

/// Seed the satisfied set from the transcript when the bag has none.
///
/// The bag is built per host and is not carried in the snapshot, so a run
/// re-driven elsewhere starts with an empty set even where the transcript
/// already records the calls that satisfied an obligation. Without this, a
/// dependent call is refused for a prerequisite that is right there in what
/// was stored.
///
/// A populated set always wins, because an in-process dispatch has already
/// recorded the live entries.
///
/// Rebuilt from THIS run's messages rather than the whole transcript: an
/// obligation is a statement about what this run has done, and an earlier
/// run's call would otherwise authorise this run's dependent one without this
/// run having done anything — the same class of error as a failed call
/// authorising a dependent one.
///
/// A call block alone records only that the model asked. Pairing it with a
/// durable non-error result is what stops a failed tool authorising what
/// depends on it.
#[pyfunction]
#[pyo3(name = "_rehydrate_satisfied_from_history")]
fn rehydrate_satisfied_from_history(
    py: Python<'_>,
    helpers: Bound<'_, PyAny>,
    engine: Bound<'_, PyAny>,
) -> PyResult<()> {
    if helpers.is_none() {
        return Ok(());
    }
    let Ok(bag) = helpers.cast::<PyDict>() else {
        return Ok(());
    };
    if let Some(existing) = bag.get_item("tool_preconditions.satisfied")?
        && existing.len().unwrap_or(0) > 0
    {
        return Ok(());
    }
    let history = history_messages(&engine)?;
    let run_messages: Vec<&Message> = history
        .iter()
        .filter(|m| loop_decisions::is_this_run_message(m))
        .collect();
    if run_messages.is_empty() {
        return Ok(());
    }
    let preconditions = py.import("protocore.runtime.tool_preconditions")?;
    let satisfied = pyo3::types::PySet::empty(py)?;
    let mut pending: IndexMap<String, (String, Value)> = IndexMap::new();
    for message in run_messages {
        for block in &message.content_blocks {
            match block {
                ContentBlock::ToolUse {
                    tool_call_id,
                    name,
                    arguments_json,
                } => {
                    let arguments = match serde_json::from_str::<Value>(arguments_json) {
                        Ok(Value::Object(map)) => Value::Object(map),
                        _ => Value::Object(Map::new()),
                    };
                    pending.insert(tool_call_id.clone(), (name.clone(), arguments));
                }
                ContentBlock::ToolResult {
                    tool_call_id,
                    is_error,
                    ..
                } => {
                    if *is_error {
                        continue;
                    }
                    let Some((tool_name, arguments)) = pending.shift_remove(tool_call_id) else {
                        continue;
                    };
                    let kwargs = PyDict::new(py);
                    kwargs.set_item("tool_name", tool_name)?;
                    kwargs.set_item("arguments", json_to_py(py, &arguments)?)?;
                    kwargs.set_item("satisfied", &satisfied)?;
                    preconditions.call_method("record_satisfaction", (), Some(&kwargs))?;
                }
                _ => {}
            }
        }
    }
    if satisfied.is_empty() {
        return Ok(());
    }
    let mut names: Vec<String> = Vec::new();
    for item in satisfied.iter() {
        names.push(item.extract()?);
    }
    names.sort();
    let key: String = preconditions
        .getattr("SATISFIED_PRECONDITIONS_KEY")?
        .extract()?;
    bag.set_item(key, PyList::new(py, names)?)?;
    Ok(())
}

/// The metadata a replayed dispatch hands its tool.
///
/// Mirrors what the dispatcher itself composes, so a replay's context carries
/// the same helper namespace and the same sanitised run envelope the live
/// dispatch would have seen.
#[pyfunction]
#[pyo3(name = "_build_replay_metadata")]
fn build_replay_metadata(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let metadata = PyDict::new(py);
    let Ok(helpers) = engine.getattr("_helpers") else {
        return Ok(metadata.into_any().unbind());
    };
    if !helpers.is_truthy().unwrap_or(false) {
        return Ok(metadata.into_any().unbind());
    }
    // Seed the re-drive from the transcript, so an obligation checked on the
    // replay path sees the same set the live recording produced.
    rehydrate_satisfied_from_history(py, helpers.clone(), engine)?;
    metadata.set_item(loop_decisions::HELPERS_METADATA_KEY, &helpers)?;
    merge_run_metadata_into(metadata.clone(), helpers)?;
    Ok(metadata.into_any().unbind())
}

/// Mark a path as chunking-started after a successful chunkable write.
///
/// Only the runtime's own chunk tools advance this: a per-tenant flagged tool
/// drives the recovery wording, but its append-resume semantics are its own.
#[pyfunction]
#[pyo3(name = "_record_chunk_write_success")]
fn record_chunk_write_success(
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<()> {
    let name: String = tool_call.getattr("name")?.extract()?;
    if !CHUNKABLE_CONTENT_MUTATION_ALLOWLIST.contains(&name.as_str()) {
        return Ok(());
    }
    let args = arguments_of(&tool_call)?;
    if !args.contains_key("content") {
        return Ok(());
    }
    let path = loop_decisions::truncated_call_path(&args);
    if path == loop_decisions::TRUNCATED_CALL_DISPLAY_PLACEHOLDER {
        return Ok(());
    }
    engine
        .getattr("_mid_chunked_write_paths")?
        .call_method1("add", (&path,))?;
    let counts = engine.getattr("_truncation_recovery_prompt_counts")?;
    let _ = counts.call_method1("pop", (&path, counts.py().None()));
    Ok(())
}

// ---------------------------------------------------------------------------
// the draft a refusal must not throw away
// ---------------------------------------------------------------------------

/// Preserve the first substantive terminal draft, and refuse a regression.
///
/// Without this, a run whose first terminal call was refused and whose repair
/// turn came back with an empty or much shorter body loses the answer it had
/// already written. The first substantive draft is kept, and a later body that
/// regresses is refused once — after which the regressed body is allowed
/// through, so the run finalises rather than looping.
#[pyfunction]
#[pyo3(name = "_resolve_terminal_candidate_corrective")]
fn resolve_terminal_candidate_corrective(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    corrective: Option<String>,
) -> PyResult<Py<PyAny>> {
    let as_py = |value: &Option<String>| -> Py<PyAny> {
        match value {
            None => py.None(),
            Some(text) => PyString::new(py, text).into_any().unbind(),
        }
    };
    let rc = rc_snapshot(&engine)?;
    if !rc.terminal_candidate_preserve_enabled {
        return Ok(as_py(&corrective));
    }
    let args = arguments_of(&tool_call)?;
    let message = loop_decisions::terminal_candidate_message(&args);
    let message_chars = message.chars().count() as i64;
    let min_chars = std::cmp::max(0, rc.terminal_answer_min_message_chars);
    let is_substantive = message_chars >= std::cmp::max(1, min_chars);

    let saved = engine.getattr("_terminal_candidate")?;
    let held = saved
        .cast::<PyDict>()
        .ok()
        .filter(|held| {
            held.get_item("substantive")
                .ok()
                .flatten()
                .map(|value| value.is_truthy().unwrap_or(false))
                .unwrap_or(false)
        });
    let run_id = run_id_of(&engine)?;
    let tenant_id: String = cfg(&engine)?.getattr("tenant_id")?.str()?.extract()?;

    if let Some(held) = held {
        // A substantive draft is already preserved. A regression is an empty
        // body, or one shorter than the floor where a floor is set.
        let regressed = message.is_empty() || (min_chars > 0 && message_chars < min_chars);
        if !regressed {
            // This body is substantive too — defer to the ordinary verdict and
            // leave the preserved draft alone.
            return Ok(as_py(&corrective));
        }
        let saved_chars = held
            .get_item("message_chars")?
            .map(|value| value.str().and_then(|s| s.extract::<String>()))
            .transpose()?
            .unwrap_or_else(|| "None".to_string());
        if !engine.getattr("_terminal_candidate_reveto_used")?.is_truthy()? {
            engine.setattr("_terminal_candidate_reveto_used", true)?;
            let forced = corrective.clone().unwrap_or_else(|| {
                loop_decisions::TERMINAL_CANDIDATE_REVETO_FALLBACK.to_string()
            });
            warn(
                py,
                &format!(
                    "DIAG terminal_candidate.regressed run={run_id} tenant={tenant_id} action=reveto saved_chars={saved_chars} new_chars={message_chars}"
                ),
            )?;
            return Ok(PyString::new(py, &forced).into_any().unbind());
        }
        // The repair credit is spent — let the regressed body through so the
        // run finalises rather than looping.
        warn(
            py,
            &format!(
                "DIAG terminal_candidate.regressed run={run_id} tenant={tenant_id} action=allow saved_chars={saved_chars} new_chars={message_chars}"
            ),
        )?;
        return Ok(py.None());
    }

    // Nothing substantive held yet. Preserve this body only when the verdict
    // is a refusal AND the body is worth keeping.
    if corrective.as_deref().is_some_and(|text| !text.is_empty()) && is_substantive {
        let hash = loop_decisions::terminal_candidate_hash(&message);
        let candidate = PyDict::new(py);
        candidate.set_item("tool", tool_call.getattr("name")?)?;
        candidate.set_item(
            "args",
            terminal_candidate_snapshot_args(py, tool_call.clone())?,
        )?;
        candidate.set_item("veto_reason", "pre_dispatch_terminal_verify")?;
        candidate.set_item("candidate_hash", &hash)?;
        candidate.set_item("message_chars", message_chars)?;
        candidate.set_item("substantive", true)?;
        engine.setattr("_terminal_candidate", candidate)?;
        warn(
            py,
            &format!(
                "DIAG terminal_candidate.preserved run={run_id} tenant={tenant_id} chars={message_chars} hash={hash}"
            ),
        )?;
    }
    Ok(as_py(&corrective))
}

/// Whether a preserved draft stands behind this terminal call.
#[pyfunction]
#[pyo3(name = "_terminal_candidate_repair_applies")]
fn terminal_candidate_repair_applies(
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<bool> {
    if !rc_snapshot(&engine)?.terminal_candidate_preserve_enabled {
        return Ok(false);
    }
    let Some(expected) = expected_terminal_tool(&engine)? else {
        return Ok(false);
    };
    let name: String = tool_call.getattr("name")?.extract()?;
    if name != expected {
        return Ok(false);
    }
    let saved = engine.getattr("_terminal_candidate")?;
    let Ok(held) = saved.cast::<PyDict>() else {
        return Ok(false);
    };
    Ok(held
        .get_item("substantive")?
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false))
}

/// Whether this terminal call is checked once before it is dispatched.
#[pyfunction]
#[pyo3(name = "_pre_dispatch_terminal_verify_applies")]
fn pre_dispatch_terminal_verify_applies(
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<bool> {
    let rc = rc_snapshot(&engine)?;
    if !rc.pre_dispatch_terminal_verify_enabled {
        return Ok(false);
    }
    let Some(expected) = expected_terminal_tool(&engine)? else {
        return Ok(false);
    };
    let name: String = tool_call.getattr("name")?.extract()?;
    if name != expected {
        return Ok(false);
    }
    if engine
        .getattr("_pre_dispatch_terminal_verify_used")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false)
    {
        return Ok(false);
    }
    let used: i64 = engine
        .getattr("_self_verify_extra_turns_used")
        .ok()
        .and_then(|value| value.extract().ok())
        .unwrap_or(0);
    if used >= rc.pre_terminal_self_verify_max_extra_turns {
        return Ok(false);
    }
    Ok(!cfg(&engine)?
        .getattr("pre_dispatch_terminal_verify_trigger")?
        .is_none())
}

/// The correction that check asks for, or nothing.
///
/// A check that raises never breaks the dispatch: it is recorded and the call
/// goes through, because a broken verifier must not be able to stop a run
/// answering.
#[pyfunction]
#[pyo3(name = "_resolve_pre_dispatch_terminal_veto")]
fn resolve_pre_dispatch_terminal_veto(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let trigger = cfg(&engine)?.getattr("pre_dispatch_terminal_verify_trigger")?;
    if trigger.is_none() {
        return Ok(py.None());
    }
    let corrective = match trigger.call1((&engine, &tool_call)) {
        Ok(value) => value,
        Err(err) => {
            let detail = err.value(py).str()?.extract::<String>()?;
            warn(
                py,
                &format!(
                    "DIAG query.pre_dispatch_terminal_verify.trigger_failed run={} error={detail}",
                    run_id_of(&engine)?
                ),
            )?;
            return Ok(py.None());
        }
    };
    if !corrective.is_truthy()? {
        return Ok(py.None());
    }
    Ok(corrective.unbind())
}

// ---------------------------------------------------------------------------
// a tool that keeps failing the same way
// ---------------------------------------------------------------------------

/// Track the same-tool, same-error streak and take the tool away at the cap.
///
/// A success of ANY tool breaks the streak, because "consecutive" means what
/// it says: a failure, a success, then two more failures is not three in a
/// row. A soft error that opted out of capping — an ordinary non-zero exit
/// used as data — neither advances the streak nor resets it, exactly as the
/// dispatcher treats it.
///
/// On the cap the tool is taken away for the rest of the run and one
/// corrective turn is returned, once: the latch lives on the engine, so a run
/// resumed elsewhere does not repeat it.
#[pyfunction]
#[pyo3(name = "_circuit_breaker_track_and_maybe_trip")]
fn circuit_breaker_track_and_maybe_trip(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    outcome: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let tool_name: String = tool_call.getattr("name")?.extract()?;
    if !outcome.getattr("is_error")?.is_truthy()? {
        engine.setattr("_circuit_breaker_streak", py.None())?;
        return Ok(py.None());
    }
    let metadata = match py_to_value(&outcome.getattr("metadata")?)? {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let cap_eligible = match metadata.get(TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY) {
        Some(Value::Bool(flag)) => *flag,
        _ => true,
    };
    if !cap_eligible {
        return Ok(py.None());
    }
    let broken = engine.getattr("_circuit_broken_tools")?;
    if broken.contains(&tool_name)? {
        return Ok(py.None());
    }
    let error_kind = outcome.getattr("error_kind")?;
    let error_class: String = if error_kind.is_none() {
        "error".to_string()
    } else {
        match error_kind.getattr("value") {
            Ok(value) => value.str()?.extract()?,
            Err(_) => error_kind.str()?.extract()?,
        }
    };

    let state = engine.getattr("_circuit_breaker_streak")?;
    let mut count: i64 = 0;
    let mut last_tool: Option<String> = None;
    let mut last_class: Option<String> = None;
    if let Ok(held) = state.cast::<PyDict>() {
        last_tool = held
            .get_item("tool_name")?
            .and_then(|value| value.extract::<String>().ok());
        last_class = held
            .get_item("error_class")?
            .and_then(|value| value.extract::<String>().ok());
        if let Some(raw) = held.get_item("count")?
            && let Ok(value) = raw.extract::<i64>()
            && value >= 0
        {
            count = value;
        }
    }
    count = if last_tool.as_deref() == Some(tool_name.as_str())
        && last_class.as_deref() == Some(error_class.as_str())
    {
        count + 1
    } else {
        1
    };
    let streak = PyDict::new(py);
    streak.set_item("tool_name", &tool_name)?;
    streak.set_item("error_class", &error_class)?;
    streak.set_item("count", count)?;
    engine.setattr("_circuit_breaker_streak", streak)?;

    let cap = resolve_max_consecutive_tool_errors(engine.clone())?;
    if count < cap {
        return Ok(py.None());
    }
    broken.call_method1("add", (&tool_name,))?;
    warn(
        py,
        &format!(
            "DIAG query.circuit_breaker.tripped run={} tenant={} tool={tool_name} error_class={error_class} count={count} cap={cap}",
            run_id_of(&engine)?,
            cfg(&engine)?.getattr("tenant_id")?.str()?
        ),
    )?;
    let notified = engine.getattr("_circuit_breaker_notified_tools")?;
    if notified.contains(&tool_name)? {
        return Ok(py.None());
    }
    notified.call_method1("add", (&tool_name,))?;
    Ok(
        PyString::new(py, &loop_decisions::circuit_breaker_corrective_text(&tool_name))
            .into_any()
            .unbind(),
    )
}

// ---------------------------------------------------------------------------
// what a dispatch leaves in the transcript
// ---------------------------------------------------------------------------

/// Take the evidence a tool produced, or refuse the outcome that carried it.
///
/// Evidence on an unsuccessful dispatch is refused rather than dropped: the
/// stored record rejects that shape at construction, and refusing keeps the
/// runtime closed if some other dispatcher ever builds one directly. Evidence
/// with no registered producer is refused for the same reason — an unbound
/// claim is not evidence.
#[pyfunction]
#[pyo3(name = "_ingest_tool_evidence")]
fn ingest_tool_evidence(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    outcome: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let records = outcome.getattr("evidence_records")?;
    if !records.is_truthy()? {
        return Ok(outcome.unbind());
    }
    let refuse = |content: &str| -> PyResult<Py<PyAny>> {
        let dispatch = py.import("protocore.runtime.tool_dispatch")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("success", false)?;
        kwargs.set_item("is_error", true)?;
        kwargs.set_item(
            "error_kind",
            dispatch.getattr("DispatchErrorKind")?.getattr("execution")?,
        )?;
        kwargs.set_item("content", content)?;
        kwargs.set_item("evidence_records", PyTuple::empty(py))?;
        Ok(py
            .import("dataclasses")?
            .call_method("replace", (&outcome,), Some(&kwargs))?
            .unbind())
    };
    if outcome.getattr("is_error")?.is_truthy()? || !outcome.getattr("success")?.is_truthy()? {
        return refuse("tool evidence is invalid on an unsuccessful dispatch");
    }
    let producer = outcome.getattr("evidence_producer")?;
    if producer.is_none() {
        return refuse("tool evidence has no registered producer binding");
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("producer", &producer)?;
    match engine.call_method("append_tool_evidence", (&records,), Some(&kwargs)) {
        Ok(_) => Ok(outcome.unbind()),
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyValueError>(py) => {
            let kind = err.get_type(py).name()?.extract::<String>()?;
            warn(
                py,
                &format!(
                    "tool evidence rejected run={} call_id={} error={kind}",
                    run_id_of(&engine)?,
                    outcome.getattr("tool_call")?.getattr("id")?.str()?
                ),
            )?;
            let detail: String = err.value(py).str()?.extract()?;
            refuse(&format!("tool evidence rejected: {detail}"))
        }
        Err(err) => Err(err),
    }
}

/// Append a deferred result and forget the call it answers.
///
/// The parallel path's counterpart to the tail of a serial dispatch, without
/// the persist, so a caller can append several and persist once. Every
/// observation the serial path makes is made here too — the byte production, a
/// run-level obligation, the read-back gate and the chunk bookkeeping — so the
/// two paths leave the same state behind.
#[pyfunction]
#[pyo3(name = "_apply_deferred_tool_history")]
#[pyo3(signature = (engine, tool_call, outcome, *, track_circuit_breaker=true))]
fn apply_deferred_tool_history(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    outcome: Bound<'_, PyAny>,
    track_circuit_breaker: bool,
) -> PyResult<()> {
    let is_error = outcome.getattr("is_error")?.is_truthy()?;
    let content: String = outcome.getattr("content")?.extract()?;
    if !is_error {
        record_chunk_write_success(engine.clone(), tool_call.clone())?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("is_error", is_error)?;
    py.import("protocore.runtime.longfile_convergence")?.call_method(
        "observe_tool_result",
        (&engine, &tool_call, &content),
        Some(&kwargs),
    )?;
    py.import("protocore.runtime.run_tool_preconditions")?.call_method(
        "observe_tool_result",
        (&engine, &tool_call, &content),
        Some(&kwargs),
    )?;
    py.import("protocore.runtime.pending_reads")?.call_method(
        "observe_tool_result",
        (&engine, &tool_call, outcome.getattr("metadata")?),
        Some(&kwargs),
    )?;

    let call_id: String = tool_call.getattr("id")?.extract()?;
    let hinted = tool_result_content_with_finalization_hint(outcome.clone())?;
    let metadata: IndexMap<String, Value> = match py_to_value(&outcome.getattr("metadata")?)? {
        Value::Object(map) => map.into_iter().collect(),
        _ => IndexMap::new(),
    };
    let result = Message {
        role: MessageRole::Tool,
        content_blocks: vec![ContentBlock::ToolResult {
            tool_call_id: call_id.clone(),
            content: hinted,
            is_error,
            metadata,
        }],
        reasoning_content: None,
        created_at: utc_now(),
        metadata: IndexMap::new(),
    };
    let history = engine.getattr("history")?;
    history.call_method1("append", (message_to_py(py, result)?,))?;

    // Appended after this call's own result so the order stays valid. Skipped
    // for a terminal-gate refusal, which must not read as a tool failure.
    if track_circuit_breaker {
        let corrective =
            circuit_breaker_track_and_maybe_trip(py, engine.clone(), tool_call, outcome)?;
        if !corrective.bind(py).is_none() {
            append_synthetic_turn(
                py,
                &engine,
                MessageRole::User,
                &corrective.bind(py).extract::<String>()?,
                SYNTHETIC_RECOVERY_CIRCUIT_BREAKER,
            )?;
        }
    }
    engine.call_method1("forget_tool_name", (call_id,))?;
    Ok(())
}

/// Rewrite the buffered envelopes so they carry the outcome that stands.
///
/// A parallel batch runs its calls together and reports them in the order the
/// model asked for, and the cap decisions are transcript-order state, so a
/// replay may rewrite an outcome after the batch has already produced its
/// envelope. What a reader sees must say what the transcript stores.
#[pyfunction]
#[pyo3(name = "_rewrite_deferred_tool_result_events")]
fn rewrite_deferred_tool_result_events(
    py: Python<'_>,
    events: Bound<'_, PyAny>,
    outcome: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let call_id: String = outcome.getattr("tool_call")?.getattr("id")?.extract()?;
    let success = outcome.getattr("success")?.is_truthy()?;
    let content: String = outcome.getattr("content")?.extract()?;
    let error_kind = outcome.getattr("error_kind")?;
    let metadata = outcome.getattr("metadata")?;
    let out = PyList::empty(py);
    for item in events.try_iter()? {
        let item = item?;
        let kind: String = match item.getattr("type")?.getattr("value") {
            Ok(value) => value.str()?.extract()?,
            Err(_) => item.getattr("type")?.str()?.extract()?,
        };
        let event_payload = item.getattr("payload")?;
        let same_call = event_payload
            .call_method1("get", ("tool_call_id",))?
            .extract::<Option<String>>()
            .unwrap_or(None)
            .as_deref()
            == Some(call_id.as_str());
        if kind != "tool_result" || !same_call {
            out.append(item)?;
            continue;
        }
        let rewritten = PyDict::new(py);
        for (key, value) in event_payload.cast::<PyDict>()?.iter() {
            rewritten.set_item(key, value)?;
        }
        rewritten.set_item("success", success)?;
        if let Some(blocks) = rewritten.get_item("content_blocks")?
            && let Ok(blocks) = blocks.cast::<PyList>()
        {
            let new_blocks = PyList::empty(py);
            for block in blocks.iter() {
                match block.cast::<PyDict>() {
                    Ok(mapping) => {
                        let copy = PyDict::new(py);
                        for (key, value) in mapping.iter() {
                            copy.set_item(key, value)?;
                        }
                        if copy
                            .get_item("type")?
                            .map(|value| value.str().and_then(|s| s.extract::<String>()))
                            .transpose()?
                            .as_deref()
                            == Some("text")
                        {
                            copy.set_item("text", &content)?;
                        }
                        new_blocks.append(copy)?;
                    }
                    Err(_) => new_blocks.append(block)?,
                }
            }
            rewritten.set_item("content_blocks", new_blocks)?;
        }
        if !success {
            let error = PyDict::new(py);
            if let Some(existing) = rewritten.get_item("error")?
                && let Ok(mapping) = existing.cast::<PyDict>()
            {
                for (key, value) in mapping.iter() {
                    error.set_item(key, value)?;
                }
            }
            if !error_kind.is_none() {
                error.set_item("kind", error_kind.getattr("value")?)?;
            }
            error.set_item("message", &content)?;
            rewritten.set_item("error", error)?;
        } else {
            let _ = rewritten.del_item("error");
        }
        if metadata.is_truthy().unwrap_or(false) {
            let copy = PyDict::new(py);
            for (key, value) in metadata.cast::<PyDict>()?.iter() {
                copy.set_item(key, value)?;
            }
            rewritten.set_item("metadata", copy)?;
        } else {
            let _ = rewritten.del_item("metadata");
        }
        let update = PyDict::new(py);
        update.set_item("payload", rewritten)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", update)?;
        out.append(item.call_method("model_copy", (), Some(&kwargs))?)?;
    }
    Ok(out.into_any().unbind())
}

/// Store the partial text and completed calls of a failed stream attempt.
///
/// The deltas of the failed attempt already reached the reader before the
/// failure was raised, and the ordinary path appends the assistant turn at the
/// end of the stream loop — which a failure exits before. Without this the
/// reader sees the partial live and a reload does not.
#[pyfunction]
#[pyo3(name = "_persist_partial_attempt_to_history")]
fn persist_partial_attempt_to_history(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    stream_result: Bound<'_, PyAny>,
) -> PyResult<()> {
    let text: String = stream_result.getattr("text_buffer")?.extract()?;
    let reasoning: String = stream_result.getattr("reasoning_buffer")?.extract()?;
    let mut blocks: Vec<ContentBlock> = Vec::new();
    if !text.is_empty() {
        let cut: i64 = stream_result
            .getattr("narration_prefix_chars")
            .ok()
            .and_then(|value| value.extract().ok())
            .unwrap_or(0);
        blocks.extend(loop_decisions::split_answer_text_blocks(
            &text,
            usize::try_from(cut).unwrap_or(0),
        ));
    }
    for call in stream_result.getattr("tool_calls")?.try_iter()? {
        let call = call?;
        let arguments = call.getattr("arguments")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("ensure_ascii", false)?;
        let arguments_json: String = py
            .import("json")?
            .call_method("dumps", (arguments,), Some(&kwargs))?
            .extract()?;
        blocks.push(ContentBlock::ToolUse {
            tool_call_id: call.getattr("id")?.extract()?,
            name: call.getattr("name")?.extract()?,
            arguments_json,
        });
    }
    if blocks.is_empty() && reasoning.is_empty() {
        return Ok(());
    }
    let mut metadata: IndexMap<String, Value> = IndexMap::new();
    metadata.insert(
        PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY.to_string(),
        Value::Bool(true),
    );
    let turn = Message {
        role: MessageRole::Assistant,
        content_blocks: blocks,
        reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
        created_at: utc_now(),
        metadata,
    };
    engine
        .getattr("history")?
        .call_method1("append", (message_to_py(py, turn)?,))?;
    Ok(())
}

/// The recovery message for one or more calls the output cap cut.
///
/// A chunkable content mutation gets the structured write-then-append-then-seal
/// message naming the path and the per-call budget; anything else gets the
/// generic resume, so a non-content call is not misrouted into a file
/// protocol.
///
/// The continue-with-append direction is given only where a chunk has actually
/// been written for that path. A repeat truncation before any chunk landed
/// keeps the write-a-header protocol — never telling the model to append to a
/// file that does not exist — but lowers the header budget once per prior
/// unproductive prompt, so the next attempt is smaller than the one that just
/// truncated.
#[pyfunction]
#[pyo3(name = "_build_truncation_chunk_recovery_text")]
fn build_truncation_chunk_recovery_text(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    truncated_tool_calls: Bound<'_, PyAny>,
) -> PyResult<String> {
    let rc = rc_snapshot(&engine)?;
    let mut sections: Vec<String> = Vec::new();
    for call in truncated_tool_calls.try_iter()? {
        let call = call?;
        let name: String = call.getattr("name")?.extract()?;
        if !is_content_mutation_truncation(py, engine.clone(), call.clone())? {
            sections.push(
                rc.tool_call_truncation_resume_prompt
                    .replace("{tool_name}", &name),
            );
            continue;
        }
        let args = arguments_of(&call)?;
        let path = loop_decisions::truncated_call_path(&args);
        let started = engine
            .getattr("_mid_chunked_write_paths")?
            .contains(&path)?;
        let (chunk_budget, mid_note_en, mid_note_ru) = if started {
            (
                rc.write_chunk_token_budget,
                rc.truncation_chunk_recovery_mid_chunked_note_en
                    .replace("{path}", &path),
                rc.truncation_chunk_recovery_mid_chunked_note_ru
                    .replace("{path}", &path),
            )
        } else {
            let counts = engine.getattr("_truncation_recovery_prompt_counts")?;
            let prior: i64 = counts
                .call_method1("get", (&path, 0))?
                .extract()
                .unwrap_or(0);
            counts.set_item(&path, prior + 1)?;
            (
                loop_decisions::lowered_header_budget(&rc, prior),
                String::new(),
                String::new(),
            )
        };
        let render = |template: &str, note_key: &str, note: &str| -> String {
            template
                .replace("{tool_name}", &name)
                .replace("{path}", &path)
                .replace("{chunk_budget_tokens}", &chunk_budget.to_string())
                .replace(note_key, note)
        };
        let english = render(
            &rc.truncation_chunk_recovery_message_en,
            "{mid_chunked_note_en}",
            &mid_note_en,
        );
        let russian = render(
            &rc.truncation_chunk_recovery_message_ru,
            "{mid_chunked_note_ru}",
            &mid_note_ru,
        );
        sections.push(format!("{english}\n\n{russian}"));
    }
    Ok(sections.join("\n\n"))
}

/// Refuse an approved call that is not the one the run is waiting on.
///
/// The approval names one call; a caller resuming with a different id, a
/// different tool or different arguments is resuming something nobody
/// approved.
#[pyfunction]
#[pyo3(name = "_assert_history_has_matching_pending_tool_use")]
fn assert_history_has_matching_pending_tool_use(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<()> {
    let pending: Option<String> = engine
        .call_method0("pending_approval_tool_call_id")?
        .extract()?;
    let call_id: String = tool_call.getattr("id")?.extract()?;
    if pending.as_deref() != Some(call_id.as_str()) {
        // Rendered the way the interpreter renders it, because the message
        // names two identifiers and a reader compares them by eye.
        let shown = |value: &Bound<'_, PyAny>| -> PyResult<String> {
            value.repr()?.extract()
        };
        let named = shown(&engine.call_method0("pending_approval_tool_call_id")?)?;
        let got = shown(&tool_call.getattr("id")?)?;
        return Err(PyValueError::new_err(format!(
            "approved tool call is not the pending approval: expected {named}, got {got}"
        )));
    }
    let name: String = tool_call.getattr("name")?.extract()?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("ensure_ascii", false)?;
    let expected_arguments_json: String = py
        .import("json")?
        .call_method("dumps", (tool_call.getattr("arguments")?,), Some(&kwargs))?
        .extract()?;
    for message in history_messages(&engine)? {
        for block in &message.content_blocks {
            let ContentBlock::ToolUse {
                tool_call_id,
                name: block_name,
                arguments_json,
            } = block
            else {
                continue;
            };
            if tool_call_id != &call_id {
                continue;
            }
            if block_name != &name {
                return Err(PyValueError::new_err(format!(
                    "approved tool call does not match pending tool name: {call_id}"
                )));
            }
            if arguments_json != &expected_arguments_json {
                return Err(PyValueError::new_err(format!(
                    "approved tool call does not match pending tool input: {call_id}"
                )));
            }
            return Ok(());
        }
    }
    Err(PyValueError::new_err(format!(
        "approved tool call is not pending in history: {call_id}"
    )))
}

// ---------------------------------------------------------------------------
// how a turn ends when the provider fails
// ---------------------------------------------------------------------------

/// Route a failed turn to the terminal, saying what kind of failure it was.
///
/// A typed provider failure keeps the caller's kind, which is the taxonomy the
/// recovery routes on; anything else is this process crashing, and says so.
/// The two are kept apart because they demand opposite responses — one is a
/// reason to try a different endpoint and the other a reason to read a
/// traceback — and conflating them made the provider metric count our own bugs.
///
/// Any call the transcript left dangling is paired before the transition: a
/// failure can be raised after the call turn was stored but before its
/// dispatch ran, and a resume must not replay a dangling one.
///
/// The wind-down guard on the terminal hooks is engaged before the transition,
/// and only for a provider failure. It exists to stop a broken-endpoint run
/// cascading through error-only teardown hooks; an internal crash is not that,
/// and suppressing the hooks there would hide exactly the failure class a
/// deployment most wants to see.
#[pyfunction]
#[pyo3(name = "_emit_llm_terminal")]
#[pyo3(signature = (engine, exc, *, kind))]
fn emit_llm_terminal(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    exc: Bound<'_, PyAny>,
    kind: &str,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let exc = exc.unbind();
    let kind = kind.to_string();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let envelopes = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
            let engine = held.bind(py);
            let exc = exc.bind(py);
            let typed = exc.is_instance(
                &py.import("protocore.contracts.llm")?.getattr("LLMError")?,
            )?;
            let kind = if typed {
                kind.clone()
            } else {
                let name = exc.get_type().name()?.extract::<String>()?;
                let detail = exc.str()?.extract::<String>()?;
                warn(
                    py,
                    &format!(
                        "DIAG query.internal_error run={} tenant={} turn={} exception={name} message={detail}",
                        run_id_of(engine)?,
                        cfg(engine)?.getattr("tenant_id")?.str()?,
                        turn_id_of(engine)?
                    ),
                )?;
                loop_decisions::INTERNAL_ERROR_KIND.to_string()
            };
            pair_dangling_calls(py, engine)?;
            let from_state = engine.getattr("state")?;
            let guard = kind != loop_decisions::INTERNAL_ERROR_KIND
                && rc_snapshot(engine)?.skip_terminal_hooks_on_llm_error;
            engine.setattr("skip_terminal_hooks", guard)?;
            let failed = loop_state(py, "FAILED")?;
            engine.call_method1("transition_to", (failed.bind(py),))?;
            let change =
                emit_state_change(py, engine.clone(), from_state, failed.bind(py).clone(), &kind)?;

            // The classifier's verdict travels with the failure, so a reader
            // downstream can route on it without re-deriving it.
            let mut error_payload = payload(vec![
                ("kind", Value::from(kind)),
                ("message", Value::from(exc.str()?.extract::<String>()?)),
            ]);
            if let Ok(classified) = exc.getattr("classified")
                && !classified.is_none()
            {
                if let Ok(reason) = classified.getattr("reason")
                    && !reason.is_none()
                {
                    let named: String = match reason.getattr("value") {
                        Ok(value) => value.str()?.extract()?,
                        Err(_) => reason.str()?.extract()?,
                    };
                    error_payload.insert("classified_reason".to_string(), Value::from(named));
                }
                for (attr, key) in [
                    ("retryable", "retryable"),
                    ("should_compress", "should_compress"),
                    ("should_fallback", "should_fallback"),
                ] {
                    if let Ok(value) = classified.getattr(attr)
                        && !value.is_none()
                    {
                        error_payload
                            .insert(key.to_string(), Value::Bool(value.is_truthy()?));
                    }
                }
            }
            let error = event(py, EventType::Error, &run_id_of(engine)?, error_payload)?;
            let stop = event(
                py,
                EventType::MessageStop,
                &run_id_of(engine)?,
                payload(vec![
                    ("turn_id", Value::from(turn_id_of(engine)?)),
                    ("stop_reason", Value::from("error")),
                ]),
            )?;
            Ok(vec![change, error, stop])
        })?;
        for envelope in envelopes {
            emit(&driven_shared, envelope).await?;
        }
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Answer a prompt the endpoint refused as too large by compacting once.
///
/// The turn gets one attempt: a second refusal after a compaction means the
/// transcript is not the problem, and the run goes terminal rather than
/// compacting forever. A compaction that finds nothing left to free ends the
/// run naming both failures, so what the endpoint said and what the compaction
/// said are both on the record.
#[pyfunction]
#[pyo3(name = "_handle_context_window_exceeded")]
fn handle_context_window_exceeded(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    exc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let exc = exc.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let already = Python::attach(|py| {
            held.bind(py)
                .getattr("_compaction_attempted_for_current_turn")?
                .is_truthy()
        })?;
        if already {
            // Already retried — this is the endpoint's answer, not the
            // transcript's size.
            let stream = Python::attach(|py| {
                emit_llm_terminal(
                    py,
                    held.bind(py).clone(),
                    exc.bind(py).clone(),
                    "llm_context_window_exceeded",
                )
            })?;
            let iterator = Python::attach(|py| aiter_of(stream.bind(py)));
            while let Some(item) = next_item(&driven_shared, &iterator).await? {
                emit(&driven_shared, item).await?;
            }
            return Ok(());
        }

        let opening = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
            let engine = held.bind(py);
            engine.setattr("_compaction_attempted_for_current_turn", true)?;
            let from_state = engine.getattr("state")?;
            let compacting = loop_state(py, "COMPACTING")?;
            engine.call_method1("transition_to", (compacting.bind(py),))?;
            let change = emit_state_change(
                py,
                engine.clone(),
                from_state,
                compacting.bind(py).clone(),
                "reactive_413",
            )?;
            let rc = snapshot_from_py(&engine.getattr("context_manager")?.getattr("_rc")?)?;
            let budgets = budgets::derive_budgets(&rc);
            let history = history_messages(engine)?;
            let started = event(
                py,
                EventType::CompactionStarted,
                &run_id_of(engine)?,
                payload(vec![
                    ("reason", Value::from("reactive_413")),
                    (
                        "tokens_before",
                        Value::from(manager::estimate_history_tokens(&history, &rc)),
                    ),
                    (
                        "trigger_threshold",
                        Value::from(budgets.compaction_trigger_tokens),
                    ),
                    ("history_messages", Value::from(history.len() as i64)),
                    (
                        "holds_settled",
                        Value::Bool(rc_snapshot(engine)?.run_settled_enabled),
                    ),
                ]),
            )?;
            Ok(vec![change, started])
        })?;
        for envelope in opening {
            emit(&driven_shared, envelope).await?;
        }

        let started = Python::attach(|py| {
            let engine = held.bind(py);
            let kwargs = PyDict::new(py);
            kwargs.set_item("history", engine.getattr("history")?)?;
            kwargs.set_item("compaction_state", engine.getattr("compaction_state")?)?;
            kwargs.set_item("tenant_id", cfg(engine)?.getattr("tenant_id")?)?;
            kwargs.set_item("model_name", cfg(engine)?.getattr("model_name")?)?;
            kwargs.set_item(
                "observability",
                observability_context(py, engine.clone(), "structured", "compaction")?,
            )?;
            engine
                .getattr("context_manager")?
                .call_method("force_compaction", (), Some(&kwargs))
                .map(Bound::unbind)
        })?;
        let attempt = match await_py(&driven_shared, started).await {
            Ok(attempt) => attempt,
            Err(err) => {
                let exhausted = Python::attach(|py| {
                    py.import("protocore.runtime.context.compaction")
                        .and_then(|m| m.getattr("CompactionExhaustedError"))
                        .map(|cls| err.is_instance(py, &cls))
                        .unwrap_or(false)
                });
                if !exhausted {
                    return Err(err);
                }
                let ending = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
                    let engine = held.bind(py);
                    // The wind-down guard is engaged BEFORE the transition.
                    engine.setattr(
                        "skip_terminal_hooks",
                        rc_snapshot(engine)?.skip_terminal_hooks_on_llm_error,
                    )?;
                    let from_state = engine.getattr("state")?;
                    let failed = loop_state(py, "FAILED")?;
                    engine.call_method1("transition_to", (failed.bind(py),))?;
                    let change = emit_state_change(
                        py,
                        engine.clone(),
                        from_state,
                        failed.bind(py).clone(),
                        "reactive_413_compaction_exhausted",
                    )?;
                    let error = event(
                        py,
                        EventType::Error,
                        &run_id_of(engine)?,
                        payload(vec![
                            ("kind", Value::from("llm_context_window_exceeded")),
                            (
                                "message",
                                Value::from(err.value(py).str()?.extract::<String>()?),
                            ),
                            (
                                "primary_error",
                                Value::from(exc.bind(py).str()?.extract::<String>()?),
                            ),
                        ]),
                    )?;
                    let stop = event(
                        py,
                        EventType::MessageStop,
                        &run_id_of(engine)?,
                        payload(vec![
                            ("turn_id", Value::from(turn_id_of(engine)?)),
                            ("stop_reason", Value::from("error")),
                        ]),
                    )?;
                    Ok(vec![change, error, stop])
                })?;
                for envelope in ending {
                    emit(&driven_shared, envelope).await?;
                }
                return Ok(());
            }
        };

        let completed = Python::attach(|py| {
            let engine = held.bind(py);
            compaction_completed_event(py, engine, attempt.bind(py), "reactive_413")
        })?;
        emit(&driven_shared, completed).await?;

        // This path compacts directly rather than through the routine pass, so
        // the stale prompt floor is cleared here too: what it described no
        // longer exists, and leaving it would drive one spurious compaction at
        // the next turn before the next call self-heals it.
        let persisting = Python::attach(|py| {
            let engine = held.bind(py);
            engine.setattr("last_observed_prompt_tokens", 0_i64)?;
            engine.call_method0("_persist_snapshot").map(Bound::unbind)
        })?;
        await_py(&driven_shared, persisting).await?;

        let resumed = Python::attach(|py| {
            let engine = held.bind(py);
            let from_state = engine.getattr("state")?;
            let running = loop_state(py, "RUNNING")?;
            engine.call_method1("transition_to", (running.bind(py),))?;
            emit_state_change(
                py,
                engine.clone(),
                from_state,
                running.bind(py).clone(),
                "reactive_413_compaction_completed",
            )
        })?;
        emit(&driven_shared, resumed).await?;
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// What one finished compaction pass freed.
fn compaction_completed_event(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    attempt: &Bound<'_, PyAny>,
    reason: &str,
) -> PyResult<Py<PyAny>> {
    let tier = |name: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
        let value = attempt.getattr(name)?;
        Ok(if value.is_none() { None } else { Some(value) })
    };
    let tier1 = tier("tier1")?;
    let tier2 = tier("tier2")?;
    let freed = match &tier1 {
        Some(tier) => tier.getattr("tokens_freed")?.extract::<i64>()?,
        None => 0,
    };
    let summarised = match &tier2 {
        Some(tier) => tier.getattr("turns_summarised")?.extract::<i64>()?,
        None => 0,
    };
    let blobs = match &tier1 {
        Some(tier) => Value::Array(
            tier.getattr("blob_refs_created")?
                .try_iter()?
                .map(|item| Ok(Value::from(item?.extract::<String>()?)))
                .collect::<PyResult<Vec<Value>>>()?,
        ),
        None => Value::Array(Vec::new()),
    };
    event(
        py,
        EventType::CompactionCompleted,
        &run_id_of(engine)?,
        payload(vec![
            ("reason", Value::from(reason)),
            (
                "tokens_before",
                Value::from(attempt.getattr("tokens_before")?.extract::<i64>()?),
            ),
            (
                "tokens_after",
                Value::from(attempt.getattr("tokens_after")?.extract::<i64>()?),
            ),
            ("tier1_freed", Value::from(freed)),
            ("tier2_summarised", Value::from(summarised)),
            ("blob_refs_created", blobs),
        ]),
    )
}

/// The per-turn answer to "could a hook match this tool name?".
///
/// Built once and asked many times. A registry that cannot be listed is
/// answered conservatively — every tool could be gated — which puts the turn
/// back on the serial path rather than risking a batch that leaks approvals.
/// No enabled hooks means no tool can be gated, and the predicate says so for
/// every name.
#[pyfunction]
#[pyo3(name = "_pre_tool_use_match_predicate")]
fn pre_tool_use_match_predicate(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let hooks = engine.getattr("hooks").ok().filter(|value| !value.is_none());
    let Some(hooks) = hooks else {
        return Ok(Settled::value(py, py.None())?.into_any());
    };
    let held = engine.unbind();
    let hooks = hooks.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let started = Python::attach(|py| {
            let engine = held.bind(py);
            let kwargs = PyDict::new(py);
            kwargs.set_item(
                "event",
                facade_member(py, "protocore.contracts.types", "HookEvent", "pre_tool_use")?,
            )?;
            hooks
                .bind(py)
                .call_method(
                    "list",
                    (cfg(engine)?.getattr("tenant_id")?,),
                    Some(&kwargs),
                )
                .map(Bound::unbind)
        });
        let listed = match started {
            Ok(awaitable) => await_py(&driven_shared, awaitable).await,
            Err(err) => Err(err),
        };
        let Ok(listed) = listed else {
            return Python::attach(|py| -> PyResult<Py<PyAny>> {
                warn(
                    py,
                    &format!(
                        "DIAG query.pre_tool_use_predicate.list_failed tenant={} — falling back to serial dispatch for the turn",
                        cfg(held.bind(py))?.getattr("tenant_id")?.str()?
                    ),
                )?;
                Ok(Py::new(py, HookMatchPredicate { matchers: None })?.into_any())
            });
        };
        Python::attach(|py| {
            let mut matchers: Vec<IndexMap<String, Value>> = Vec::new();
            for hook in listed.bind(py).try_iter()? {
                let hook = hook?;
                let enabled = hook
                    .getattr("enabled")
                    .map(|value| value.is_truthy().unwrap_or(true))
                    .unwrap_or(true);
                if !enabled {
                    continue;
                }
                let declared = hook
                    .getattr("matchers")
                    .ok()
                    .filter(|value| value.is_truthy().unwrap_or(false));
                let read = match declared {
                    None => IndexMap::new(),
                    Some(value) => match py_to_value(&value)? {
                        Value::Object(map) => map.into_iter().collect(),
                        _ => IndexMap::new(),
                    },
                };
                matchers.push(read);
            }
            Ok(Py::new(
                py,
                HookMatchPredicate {
                    matchers: Some(matchers),
                },
            )?
            .into_any())
        })
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// The per-turn answer to "could a hook match this tool name?".
///
/// Holding nothing means the registry could not be listed, and every name is
/// answered yes.
#[pyclass(frozen, name = "_HookMatchPredicate", module = "protocore.runtime.query")]
pub(crate) struct HookMatchPredicate {
    matchers: Option<Vec<IndexMap<String, Value>>>,
}

#[pymethods]
impl HookMatchPredicate {
    fn __call__(&self, tool_name: &str) -> bool {
        let Some(matchers) = &self.matchers else {
            return true;
        };
        matchers
            .iter()
            .any(|declared| loop_decisions::hook_matchers_could_match_tool(declared, tool_name))
    }
}

/// Dispatch one delegation under both the group width and the tree budget.
///
/// The slot is taken for the child's whole run and given back in a finally, so
/// a child that raised does not keep one.
#[pyfunction]
#[pyo3(name = "_dispatch_subagent_under_semaphore")]
#[pyo3(signature = (engine, tool_call, semaphore, budget, *, dispatch_order=None, dispatch_group=None))]
fn dispatch_subagent_under_semaphore(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    semaphore: Bound<'_, PyAny>,
    budget: Bound<'_, PyAny>,
    dispatch_order: Option<i64>,
    dispatch_group: Option<String>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let tool_call = tool_call.unbind();
    let semaphore = semaphore.unbind();
    let budget = budget.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let taking = Python::attach(|py| {
            semaphore.bind(py).call_method0("acquire").map(Bound::unbind)
        })?;
        await_py(&driven_shared, taking).await?;
        let outcome = async {
            let taking = Python::attach(|py| {
                budget.bind(py).call_method0("acquire").map(Bound::unbind)
            })?;
            let permit = await_py(&driven_shared, taking).await?;
            let drained = drain_deferred(
                &driven_shared,
                &held,
                &tool_call,
                dispatch_order,
                dispatch_group.as_deref(),
                Some(&permit),
            )
            .await;
            let releasing = Python::attach(|py| {
                permit.bind(py).call_method0("release").map(Bound::unbind)
            })?;
            await_py(&driven_shared, releasing).await?;
            drained
        }
        .await;
        Python::attach(|py| -> PyResult<()> {
            semaphore.bind(py).call_method0("release")?;
            Ok(())
        })?;
        outcome
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Inject one self-check turn before the run finalises, at most once.
///
/// Persisted immediately, before the next call opens: a crash between the
/// injection and the next persistence boundary would otherwise lose both the
/// correction and the latch, and the resumed run would either re-ask or
/// finalise without it.
#[pyfunction]
#[pyo3(name = "_maybe_inject_pre_terminal_self_verify")]
fn maybe_inject_pre_terminal_self_verify(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let refused = |py: Python<'_>| -> PyResult<Py<PyAny>> {
        Ok(Settled::value(py, false.into_pyobject(py)?.to_owned().into_any().unbind())?.into_any())
    };
    let rc = rc_snapshot(&engine)?;
    if !rc.pre_terminal_self_verify_enabled {
        return refused(py);
    }
    if engine
        .getattr("_pre_terminal_self_verify_used")
        .map(|value| value.is_truthy().unwrap_or(false))
        .unwrap_or(false)
    {
        return refused(py);
    }
    let used: i64 = engine
        .getattr("_self_verify_extra_turns_used")
        .ok()
        .and_then(|value| value.extract().ok())
        .unwrap_or(0);
    if used >= rc.pre_terminal_self_verify_max_extra_turns {
        return refused(py);
    }
    let trigger = cfg(&engine)?.getattr("pre_terminal_self_verify_trigger")?;
    if trigger.is_none() {
        return refused(py);
    }
    let corrective = match trigger.call1((&engine,)) {
        Ok(value) => value,
        Err(err) => {
            let detail = err.value(py).str()?.extract::<String>()?;
            warn(
                py,
                &format!(
                    "DIAG query.pre_terminal_self_verify.trigger_failed run={} error={detail}",
                    run_id_of(&engine)?
                ),
            )?;
            return refused(py);
        }
    };
    if !corrective.is_truthy()? {
        return refused(py);
    }
    let text: String = corrective.extract()?;
    engine.setattr("_pre_terminal_self_verify_used", true)?;
    engine.setattr("_self_verify_extra_turns_used", used + 1)?;
    append_synthetic_turn(
        py,
        &engine,
        MessageRole::User,
        &text,
        SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY,
    )?;
    let held = engine.clone().unbind();
    let run_id = run_id_of(&engine)?;
    let tenant_id: String = cfg(&engine)?.getattr("tenant_id")?.str()?.extract()?;
    let turn_id = turn_id_of(&engine)?;
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let persisting = Python::attach(|py| {
            held.bind(py)
                .call_method0("_persist_snapshot")
                .map(Bound::unbind)
        })?;
        await_py(&driven_shared, persisting).await?;
        Python::attach(|py| {
            warn(
                py,
                &format!(
                    "DIAG query.pre_terminal_self_verify.injected run={run_id} tenant={tenant_id} turn={turn_id}"
                ),
            )?;
            Ok(true.into_pyobject(py)?.to_owned().into_any().unbind())
        })
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

// ---------------------------------------------------------------------------
// dispatching without touching the transcript yet
// ---------------------------------------------------------------------------

/// Run one dispatch into a buffer, leaving the transcript alone.
///
/// The ordinary dispatch appends the result and persists as its last act.
/// Under a batch that runs together the order of those appends is whatever
/// finishes first, which would break the one thing the model relies on: that
/// results appear in the order it asked for them. So this drains the
/// dispatcher into a buffer and hands back the envelopes and the outcome, and
/// the caller walks the batch in the original order afterwards.
///
/// Two refusals are answered here without invoking the dispatcher at all — the
/// wind-down's terminal-only guard and the tree's spent work budget — so a
/// batch that cannot run pays nothing to be told so, and the caller's append
/// still emits the structured refusal.
async fn drain_deferred(
    shared: &Shared,
    engine: &Py<PyAny>,
    tool_call: &Py<PyAny>,
    dispatch_order: Option<i64>,
    dispatch_group: Option<&str>,
    tree_permit: Option<&Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    let refused = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
        let engine = engine.bind(py);
        let tool_call = tool_call.bind(py);
        if terminal_only_blocks(py, engine.clone(), tool_call.clone())? {
            let name: String = tool_call.getattr("name")?.extract()?;
            let message = terminal_only_error_message(engine.clone(), &name)?;
            let call_id: String = tool_call.getattr("id")?.extract()?;
            let mut error = Map::new();
            error.insert("kind".to_string(), Value::from("terminal_only"));
            error.insert("message".to_string(), Value::from(message.clone()));
            let mut block = Map::new();
            block.insert("type".to_string(), Value::from("text"));
            block.insert("text".to_string(), Value::from(message.clone()));
            let envelope = event(
                py,
                EventType::ToolResult,
                &run_id_of(engine)?,
                payload(vec![
                    ("tool_call_id", Value::from(call_id)),
                    ("success", Value::Bool(false)),
                    ("error", Value::Object(error)),
                    ("content_blocks", Value::Array(vec![Value::Object(block)])),
                ]),
            )?;
            let dispatch = py.import("protocore.runtime.tool_dispatch")?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("tool_call", tool_call)?;
            kwargs.set_item("success", false)?;
            kwargs.set_item("content", &message)?;
            kwargs.set_item("is_error", true)?;
            kwargs.set_item(
                "error_kind",
                dispatch.getattr("DispatchErrorKind")?.getattr("execution")?,
            )?;
            kwargs.set_item("metadata", PyDict::new(py))?;
            let outcome = dispatch
                .getattr("DispatchOutcome")?
                .call((), Some(&kwargs))?;
            return Ok(Some(
                (PyList::new(py, [envelope])?, outcome)
                    .into_pyobject(py)?
                    .unbind()
                    .into_any(),
            ));
        }
        let refusal = run_work_delegation_refusal(py, engine.clone(), tool_call.clone())?;
        let refusal = refusal.bind(py);
        let message: String = refusal.get_item(0)?.extract()?;
        let reason: String = refusal.get_item(1)?.extract()?;
        if message.is_empty() {
            return Ok(None);
        }
        let ledger = resolve_run_work_ledger(py, engine.clone())?;
        let spent: String = ledger.bind(py).call_method0("spent_summary")?.extract()?;
        warn(
            py,
            &format!(
                "DIAG query.run_work_budget.delegation_refused run={} tenant={} tool={} reason={reason} {spent}",
                run_id_of(engine)?,
                cfg(engine)?.getattr("tenant_id")?.str()?,
                tool_call.getattr("name")?.str()?
            ),
        )?;
        Ok(Some(run_work_refusal_dispatch(
            py,
            engine.clone(),
            tool_call.clone(),
            &message,
            &reason,
        )?))
    })?;
    if let Some(refused) = refused {
        return Ok(refused);
    }

    let stream = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = engine.bind(py);
        let tool_call = tool_call.bind(py);
        let metadata = PyDict::new(py);
        if let Ok(helpers) = engine.getattr("_helpers")
            && helpers.is_truthy().unwrap_or(false)
        {
            // Seed the satisfied set from what was stored before the
            // dispatcher reads it, so a run re-driven elsewhere is not refused
            // for a prerequisite the transcript already holds.
            rehydrate_satisfied_from_history(py, helpers.clone(), engine.clone())?;
            metadata.set_item(loop_decisions::HELPERS_METADATA_KEY, &helpers)?;
            merge_run_metadata_into(metadata.clone(), helpers)?;
        }
        // The child's position in the batch and its fan-out group, so a runner
        // above can declare deliverables in the order the model asked rather
        // than the order they finished, scoped per group so a later group is
        // never frozen out by an earlier one. Set AFTER the merge, so a forged
        // envelope cannot shadow them.
        if let Some(order) = dispatch_order {
            metadata.set_item(SUBAGENT_DISPATCH_ORDER_METADATA_KEY, order)?;
        }
        if let Some(group) = dispatch_group {
            metadata.set_item(SUBAGENT_DISPATCH_GROUP_METADATA_KEY, group)?;
        }
        // This child's own tree slot — an object rather than data, like the
        // cancel signal — so the child can give it back while awaiting its own
        // descendants. Absent means the child holds no slot.
        if let Some(permit) = tree_permit {
            metadata.set_item(SUBAGENT_TREE_PERMIT_METADATA_KEY, permit.bind(py))?;
        }
        let ctx_kwargs = PyDict::new(py);
        let config = cfg(engine)?;
        ctx_kwargs.set_item("tenant_id", config.getattr("tenant_id")?)?;
        ctx_kwargs.set_item("account_id", config.getattr("account_id")?)?;
        ctx_kwargs.set_item("run_id", config.getattr("run_id")?)?;
        ctx_kwargs.set_item("session_id", config.getattr("session_id")?)?;
        ctx_kwargs.set_item(
            "evidence_origin",
            engine.call_method0("_engine_evidence_origin")?,
        )?;
        ctx_kwargs.set_item("evidence_admission_deferred", true)?;
        ctx_kwargs.set_item("metadata", metadata)?;
        let ctx = py
            .import("protocore.contracts.tools")?
            .getattr("ToolContext")?
            .call((), Some(&ctx_kwargs))?;

        let dispatcher = ensure_tool_dispatcher(py, engine.clone())?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("tool_call", tool_call)?;
        kwargs.set_item("ctx", ctx)?;
        // The effective policy carries the surface floor, so the gate permits
        // exactly what was advertised. Without it the batch would recompute
        // the allowed set from the raw policy and deny a tool the turn had
        // already offered.
        kwargs.set_item("visibility_policy", engine.getattr("effective_tool_policy")?)?;
        kwargs.set_item(
            "subagent_whitelist",
            engine.getattr("effective_subagent_tool_allowlist")?,
        )?;
        kwargs.set_item("timeout_seconds", rc_snapshot(engine)?.tool_timeout_seconds)?;
        kwargs.set_item("preapproved_tool_call_id", py.None())?;
        kwargs.set_item(
            "admit_evidence",
            Py::new(
                py,
                AdmitEvidence {
                    engine: engine.clone().unbind(),
                },
            )?,
        )?;
        dispatcher
            .bind(py)
            .call_method("dispatch", (), Some(&kwargs))
            .map(Bound::unbind)
    })?;

    let iterator = Python::attach(|py| aiter_of(stream.bind(py)));
    let events: Py<PyAny> =
        Python::attach(|py| Ok::<Py<PyAny>, PyErr>(PyList::empty(py).into_any().unbind()))?;
    let mut outcome: Option<Py<PyAny>> = None;
    while let Some(item) = next_item(shared, &iterator).await? {
        let is_outcome = Python::attach(|py| {
            item.bind(py).is_instance(
                &py.import("protocore.runtime.tool_dispatch")?
                    .getattr("DispatchOutcome")?,
            )
        })?;
        if is_outcome {
            outcome = Some(item);
            break;
        }
        Python::attach(|py| -> PyResult<()> {
            events.bind(py).call_method1("append", (item.bind(py),))?;
            Ok(())
        })?;
    }
    Python::attach(|py| {
        let outcome = outcome.unwrap_or_else(|| py.None());
        Ok(PyTuple::new(py, [events.bind(py).clone(), outcome.bind(py).clone()])?
            .into_any()
            .unbind())
    })
}

/// The callback a dispatch admits its evidence through.
#[pyclass(frozen, name = "_AdmitEvidence", module = "protocore.runtime.query")]
pub(crate) struct AdmitEvidence {
    engine: Py<PyAny>,
}

#[pymethods]
impl AdmitEvidence {
    fn __call__(
        &self,
        py: Python<'_>,
        records: Bound<'_, PyAny>,
        producer: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("producer", producer)?;
        Ok(self
            .engine
            .bind(py)
            .call_method("append_tool_evidence", (records,), Some(&kwargs))?
            .unbind())
    }
}

/// Run one dispatch into a buffer, leaving the transcript alone.
#[pyfunction]
#[pyo3(name = "_drain_dispatch_tool_deferred")]
#[pyo3(signature = (engine, tool_call, *, dispatch_order=None, dispatch_group=None, tree_permit=None))]
fn drain_dispatch_tool_deferred(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    dispatch_order: Option<i64>,
    dispatch_group: Option<String>,
    tree_permit: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let tool_call = tool_call.unbind();
    let permit = tree_permit
        .filter(|value| !value.is_none())
        .map(Bound::unbind);
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        drain_deferred(
            &driven_shared,
            &held,
            &tool_call,
            dispatch_order,
            dispatch_group.as_deref(),
            permit.as_ref(),
        )
        .await
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

// ---------------------------------------------------------------------------
// one tool call, end to end
// ---------------------------------------------------------------------------

/// Append a refused result, forget the call and persist.
///
/// Every refusal in the dispatch takes this shape: the reader sees the
/// envelope, the transcript keeps a NON-terminal failed result — so the loop
/// does not read the refusal as the run having answered — and what is stored
/// stays valid for a resume elsewhere.
async fn refuse_and_persist(
    shared: &Shared,
    engine: &Py<PyAny>,
    call_id: &str,
    content: &str,
) -> PyResult<()> {
    let persisting = Python::attach(|py| {
        let engine = engine.bind(py);
        let refused = Message {
            role: MessageRole::Tool,
            content_blocks: vec![ContentBlock::ToolResult {
                tool_call_id: call_id.to_string(),
                content: content.to_string(),
                is_error: true,
                metadata: IndexMap::new(),
            }],
            reasoning_content: None,
            created_at: utc_now(),
            metadata: IndexMap::new(),
        };
        engine
            .getattr("history")?
            .call_method1("append", (message_to_py(py, refused)?,))?;
        engine.call_method1("forget_tool_name", (call_id,))?;
        engine.call_method0("_persist_snapshot").map(Bound::unbind)
    })?;
    await_py(shared, persisting).await?;
    Ok(())
}

/// The envelope a refused submission is reported to the reader with.
fn withheld_event(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    call_id: &str,
    kind: &str,
    message: &str,
) -> PyResult<Py<PyAny>> {
    let mut error = Map::new();
    error.insert("kind".to_string(), Value::from(kind));
    error.insert("message".to_string(), Value::from(message));
    let mut block = Map::new();
    block.insert("type".to_string(), Value::from("text"));
    block.insert("text".to_string(), Value::from(message));
    event(
        py,
        EventType::ToolResult,
        &run_id_of(engine)?,
        payload(vec![
            ("tool_call_id", Value::from(call_id)),
            ("success", Value::Bool(false)),
            ("error", Value::Object(error)),
            ("content_blocks", Value::Array(vec![Value::Object(block)])),
        ]),
    )
}

/// What the model reads when a submission is withheld for review.
fn withheld_for_review(tool_name: &str) -> String {
    format!(
        "tool '{tool_name}' submission withheld: pre-submission verification found a problem with this answer. It was NOT submitted. Review the correction below, fix your answer, then call {tool_name} again."
    )
}

/// Drive the dispatcher once, buffering its envelopes ahead of the outcome.
async fn run_dispatcher(
    shared: &Shared,
    engine: &Py<PyAny>,
    dispatcher: &Py<PyAny>,
    tool_call: &Py<PyAny>,
    ctx: &Py<PyAny>,
    preapproved: bool,
) -> PyResult<(Vec<Py<PyAny>>, Option<Py<PyAny>>)> {
    let stream = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = engine.bind(py);
        let kwargs = PyDict::new(py);
        kwargs.set_item("tool_call", tool_call.bind(py))?;
        kwargs.set_item("ctx", ctx.bind(py))?;
        // The effective policy carries the surface floor, so the gate permits
        // exactly what the turn advertised.
        kwargs.set_item("visibility_policy", engine.getattr("effective_tool_policy")?)?;
        // The declared tool set of the agent driving this engine, when it
        // declared one — so an approval downgrade is not a way past it either.
        kwargs.set_item(
            "subagent_whitelist",
            engine.getattr("effective_subagent_tool_allowlist")?,
        )?;
        kwargs.set_item("timeout_seconds", rc_snapshot(engine)?.tool_timeout_seconds)?;
        kwargs.set_item(
            "preapproved_tool_call_id",
            if preapproved {
                tool_call.bind(py).getattr("id")?
            } else {
                py.None().into_bound(py)
            },
        )?;
        kwargs.set_item(
            "admit_evidence",
            Py::new(
                py,
                AdmitEvidence {
                    engine: engine.clone().unbind(),
                },
            )?,
        )?;
        dispatcher
            .bind(py)
            .call_method("dispatch", (), Some(&kwargs))
            .map(Bound::unbind)
    })?;
    let iterator = Python::attach(|py| aiter_of(stream.bind(py)));
    let mut buffered: Vec<Py<PyAny>> = Vec::new();
    let mut outcome: Option<Py<PyAny>> = None;
    while let Some(item) = next_item(shared, &iterator).await? {
        let is_outcome = Python::attach(|py| {
            item.bind(py).is_instance(
                &py.import("protocore.runtime.tool_dispatch")?
                    .getattr("DispatchOutcome")?,
            )
        })?;
        if is_outcome {
            outcome = Some(item);
            break;
        }
        buffered.push(item);
    }
    Ok((buffered, outcome))
}

/// Execute one call with its hooks, and leave its result in the transcript.
///
/// The dispatch lifecycle itself belongs to the dispatcher; what happens here
/// is the engine-side state — the transcript append, the snapshot, the
/// bookkeeping — kept where a reader of the engine can see it.
///
/// Before the dispatcher runs there are four ways a call is refused, each with
/// its own bound and each leaving a NON-terminal failed result so the loop does
/// not read the refusal as the run having answered: the wind-down's
/// terminal-only guard, the tree's spent work budget, the prose gate, and the
/// pre-submission check. The runtime never writes the answer itself in any of
/// them — it withholds a submission and asks.
async fn drive_dispatch_tool(
    driven_shared: &Shared,
    held: &Py<PyAny>,
    tool_call: &Py<PyAny>,
    preapproved: bool,
    synthetic_recovery: bool,
    recovery_kind: &str,
    keep_truncated_tail: bool,
) -> PyResult<()> {
    {
        let call_id: String =
            Python::attach(|py| tool_call.bind(py).getattr("id")?.extract())?;
        let tool_name: String =
            Python::attach(|py| tool_call.bind(py).getattr("name")?.extract())?;

        Python::attach(|py| pin_keep_flag(held.bind(py).clone(), tool_call.bind(py).clone()))?;

        // The wind-down's terminal-only guard. Once the nudge has fired and no
        // terminal result is in the transcript, a non-terminal call is refused
        // with a structured error pointing at finalisation. The model still
        // chooses what to say — the runtime never writes the answer.
        let blocked = Python::attach(|py| {
            terminal_only_blocks(py, held.bind(py).clone(), tool_call.bind(py).clone())
        })?;
        if blocked {
            let (envelope, message) = Python::attach(|py| -> PyResult<(Py<PyAny>, String)> {
                let engine = held.bind(py);
                let message = terminal_only_error_message(engine.clone(), &tool_name)?;
                let envelope =
                    withheld_event(py, engine, &call_id, "terminal_only", &message)?;
                Ok((envelope, message))
            })?;
            emit(driven_shared, envelope).await?;
            refuse_and_persist(driven_shared, &held, &call_id, &message).await?;
            return Ok(());
        }

        // The tree's cumulative work budget, the serial twin of the deferred
        // path's. Both routes must refuse, or a leader whose fan-out was
        // disabled keeps delegating past the budget on exactly the serial shape
        // the cumulative bound exists to catch.
        let refusal = Python::attach(|py| -> PyResult<Option<(Py<PyAny>, String)>> {
            let engine = held.bind(py);
            let refusal =
                run_work_delegation_refusal(py, engine.clone(), tool_call.bind(py).clone())?;
            let refusal = refusal.bind(py);
            let message: String = refusal.get_item(0)?.extract()?;
            let reason: String = refusal.get_item(1)?.extract()?;
            if message.is_empty() {
                return Ok(None);
            }
            let ledger = resolve_run_work_ledger(py, engine.clone())?;
            let spent: String = ledger.bind(py).call_method0("spent_summary")?.extract()?;
            warn(
                py,
                &format!(
                    "DIAG query.run_work_budget.delegation_refused run={} tenant={} tool={tool_name} reason={reason} {spent}",
                    run_id_of(engine)?,
                    cfg(engine)?.getattr("tenant_id")?.str()?
                ),
            )?;
            let refused = run_work_refusal_dispatch(
                py,
                engine.clone(),
                tool_call.bind(py).clone(),
                &message,
                &reason,
            )?;
            let refused = refused.bind(py);
            let envelope = refused.get_item(0)?.get_item(0)?.unbind();
            let hinted =
                tool_result_content_with_finalization_hint(refused.get_item(1)?.clone())?;
            Ok(Some((envelope, hinted)))
        })?;
        if let Some((envelope, hinted)) = refusal {
            emit(driven_shared, envelope).await?;
            refuse_and_persist(driven_shared, &held, &call_id, &hinted).await?;
            return Ok(());
        }

        // The prose gate. A background terminal tool is a gate and nothing
        // else: its result is filtered out of every reader-facing view, so the
        // only answer a reader can receive is the model's own prose. A run
        // about to seal on no prose at all, or on a filing notice, is refused
        // once and asked to write the answer first.
        let gate = Python::attach(|py| {
            finalize_prose_gate_applies(py, held.bind(py).clone(), tool_call.bind(py).clone())
        })?;
        if gate {
            let refused = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
                let engine = held.bind(py);
                let rc = rc_snapshot(engine)?;
                // An empty repair text would inject an empty turn; degrade to
                // letting the submission through, latching and charging
                // nothing, which is what "the gate did not fire" means.
                if rc.finalize_prose_gate_repair_text.is_empty() {
                    return Ok(None);
                }
                // Read the evidence BEFORE the refusal's own result and repair
                // turn land: that failed result reads as real work, which
                // closes the answer window the measurement is taken over.
                let pointer = pointer_answer_evidence(py, engine.clone())?;
                let pointer = pointer.bind(py);
                let attempt = if pointer.is_none() {
                    engine.setattr("_finalize_prose_gate_used", true)?;
                    0
                } else {
                    charge_pointer_answer_repair(engine.clone())?
                };
                let message = format!(
                    "tool '{tool_name}' submission withheld: write your final answer to the user as a normal assistant message FIRST, then call {tool_name} to end the run. It was NOT submitted."
                );
                let envelope =
                    withheld_event(py, engine, &call_id, "finalize_prose_gate", &message)?;
                let recorded = PyDict::new(py);
                recorded.set_item("envelope", envelope)?;
                recorded.set_item("message", &message)?;
                recorded.set_item("repair", &rc.finalize_prose_gate_repair_text)?;
                recorded.set_item("attempt", attempt)?;
                recorded.set_item("pointer", pointer)?;
                Ok(Some(recorded.into_any().unbind()))
            })?;
            if let Some(recorded) = refused {
                let (envelope, message, repair) =
                    Python::attach(|py| -> PyResult<(Py<PyAny>, String, String)> {
                        let held = recorded.bind(py);
                        Ok((
                            held.get_item("envelope")?.unbind(),
                            held.get_item("message")?.extract()?,
                            held.get_item("repair")?.extract()?,
                        ))
                    })?;
                emit(driven_shared, envelope).await?;
                let persisting = Python::attach(|py| {
                    let engine = held.bind(py);
                    let refused = Message {
                        role: MessageRole::Tool,
                        content_blocks: vec![ContentBlock::ToolResult {
                            tool_call_id: call_id.clone(),
                            content: message,
                            is_error: true,
                            metadata: IndexMap::new(),
                        }],
                        reasoning_content: None,
                        created_at: utc_now(),
                        metadata: IndexMap::new(),
                    };
                    engine
                        .getattr("history")?
                        .call_method1("append", (message_to_py(py, refused)?,))?;
                    append_synthetic_turn(
                        py,
                        engine,
                        MessageRole::User,
                        &repair,
                        SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
                    )?;
                    engine.call_method1("forget_tool_name", (&call_id,))?;
                    // Persisted at once, so a crash between the correction and
                    // the next boundary cannot lose the latch and refuse twice,
                    // nor lose the correction.
                    engine.call_method0("_persist_snapshot").map(Bound::unbind)
                })?;
                await_py(driven_shared, persisting).await?;
                Python::attach(|py| -> PyResult<()> {
                    let engine = held.bind(py);
                    let recorded = recorded.bind(py);
                    let pointer = recorded.get_item("pointer")?;
                    // The two failures are the same refusal; the second
                    // carries the sizes that identify it.
                    if pointer.is_none() {
                        warn(
                            py,
                            &format!(
                                "DIAG query.finalize_prose_gate.vetoed run={} tenant={} turn={} tool={tool_name}",
                                run_id_of(engine)?,
                                cfg(engine)?.getattr("tenant_id")?.str()?,
                                turn_id_of(engine)?
                            ),
                        )?;
                    } else {
                        let rc = rc_snapshot(engine)?;
                        let attempt: i64 = recorded.get_item("attempt")?.extract()?;
                        let path: String = pointer.get_item(0)?.extract()?;
                        let answer_chars: i64 = pointer.get_item(1)?.extract()?;
                        let written_chars: i64 = pointer.get_item(2)?.extract()?;
                        warn(
                            py,
                            &format!(
                                "DIAG query.finalize_prose_gate.pointer_answer_vetoed run={} tenant={} turn={} tool={tool_name} attempt={attempt}/{} answer_chars={answer_chars} written_chars={written_chars} max_fraction={:.3} path={path}",
                                run_id_of(engine)?,
                                cfg(engine)?.getattr("tenant_id")?.str()?,
                                turn_id_of(engine)?,
                                rc.finalize_prose_gate_pointer_max_repair_attempts,
                                rc.finalize_prose_gate_pointer_max_answer_fraction,
                            ),
                        )?;
                    }
                    Ok(())
                })?;
                return Ok(());
            }
        }

        // The gate let this through. If the pointer refusal is out of attempts
        // and the answer it objected to still stands, the run is about to seal
        // on it — the same giving-up the plain-stop path reports, said here
        // because a terminal tool reaches this seam first.
        Python::attach(|py| release_pointer_answer_repair(py, held.bind(py).clone()))?;

        // The preserved draft's own seam. The pre-submission check below
        // refuses at most once, so a corrected re-submission never re-enters
        // it, and without this the regression check would never run on the
        // repair turn. This re-runs the same decision behind the same one-shot
        // latch, keyed only on a held draft, so the two never both fire.
        let repair_applies = Python::attach(|py| {
            terminal_candidate_repair_applies(held.bind(py).clone(), tool_call.bind(py).clone())
        })?;
        if repair_applies {
            let corrective = Python::attach(|py| {
                resolve_terminal_candidate_corrective(
                    py,
                    held.bind(py).clone(),
                    tool_call.bind(py).clone(),
                    None,
                )
            })?;
            let corrective_text: Option<String> =
                Python::attach(|py| corrective.bind(py).extract().ok());
            if let Some(corrective_text) =
                corrective_text.filter(|text: &String| !text.is_empty())
            {
                let (envelope, message) =
                    Python::attach(|py| -> PyResult<(Py<PyAny>, String)> {
                        let engine = held.bind(py);
                        let message = withheld_for_review(&tool_name);
                        let envelope = withheld_event(
                            py,
                            engine,
                            &call_id,
                            "terminal_candidate_repair_reveto",
                            &message,
                        )?;
                        Ok((envelope, message))
                    })?;
                emit(driven_shared, envelope).await?;
                let persisting = Python::attach(|py| {
                    let engine = held.bind(py);
                    let refused = Message {
                        role: MessageRole::Tool,
                        content_blocks: vec![ContentBlock::ToolResult {
                            tool_call_id: call_id.clone(),
                            content: message,
                            is_error: true,
                            metadata: IndexMap::new(),
                        }],
                        reasoning_content: None,
                        created_at: utc_now(),
                        metadata: IndexMap::new(),
                    };
                    engine
                        .getattr("history")?
                        .call_method1("append", (message_to_py(py, refused)?,))?;
                    append_synthetic_turn(
                        py,
                        engine,
                        MessageRole::User,
                        &corrective_text,
                        SYNTHETIC_RECOVERY_TERMINAL_REPAIR,
                    )?;
                    engine.call_method1("forget_tool_name", (&call_id,))?;
                    engine.call_method0("_persist_snapshot").map(Bound::unbind)
                })?;
                await_py(driven_shared, persisting).await?;
                Python::attach(|py| {
                    let engine = held.bind(py);
                    warn(
                        py,
                        &format!(
                            "DIAG query.terminal_candidate_repair.revetoed run={} tenant={} turn={} tool={tool_name}",
                            run_id_of(engine)?,
                            cfg(engine)?.getattr("tenant_id")?.str()?,
                            turn_id_of(engine)?
                        ),
                    )
                })?;
                return Ok(());
            }
        }

        // The pre-submission check. For a terminal tool whose side effect
        // fires inside its own run, a check afterwards is too late to repair
        // anything, so this consults the caller's own predicate before the
        // dispatcher runs and only for the declared terminal tool.
        let applies = Python::attach(|py| {
            pre_dispatch_terminal_verify_applies(
                held.bind(py).clone(),
                tool_call.bind(py).clone(),
            )
        })?;
        if applies {
            let corrective = Python::attach(|py| -> PyResult<Option<String>> {
                let engine = held.bind(py);
                let corrective = resolve_pre_dispatch_terminal_veto(
                    py,
                    engine.clone(),
                    tool_call.bind(py).clone(),
                )?;
                let corrective = resolve_terminal_candidate_corrective(
                    py,
                    engine.clone(),
                    tool_call.bind(py).clone(),
                    corrective.bind(py).extract().ok(),
                )?;
                let corrective: Option<String> = corrective.bind(py).extract().ok();
                let corrective = corrective.filter(|text: &String| !text.is_empty());
                // Recorded on every application, whatever the verdict, so
                // "did it run, and what did it decide" is answerable from the
                // record alone rather than only when it refused.
                let cited = count_terminal_answer_cited_refs_py(tool_call.bind(py).clone())?;
                warn(
                    py,
                    &format!(
                        "DIAG query.pre_dispatch_terminal_verify.applied run={} verdict={} cited={cited} observed={}",
                        run_id_of(engine)?,
                        if corrective.is_some() { "veto" } else { "no_veto" },
                        observed_ref_ledger_size(engine.clone())?
                    ),
                )?;
                Ok(corrective)
            })?;
            if let Some(corrective) = corrective {
                let (envelope, message) =
                    Python::attach(|py| -> PyResult<(Py<PyAny>, String)> {
                        let engine = held.bind(py);
                        let used: i64 = engine
                            .getattr("_self_verify_extra_turns_used")
                            .ok()
                            .and_then(|value| value.extract().ok())
                            .unwrap_or(0);
                        engine.setattr("_pre_dispatch_terminal_verify_used", true)?;
                        engine.setattr("_self_verify_extra_turns_used", used + 1)?;
                        let message = withheld_for_review(&tool_name);
                        let envelope = withheld_event(
                            py,
                            engine,
                            &call_id,
                            "pre_dispatch_terminal_verify",
                            &message,
                        )?;
                        Ok((envelope, message))
                    })?;
                emit(driven_shared, envelope).await?;
                let persisting = Python::attach(|py| {
                    let engine = held.bind(py);
                    let refused = Message {
                        role: MessageRole::Tool,
                        content_blocks: vec![ContentBlock::ToolResult {
                            tool_call_id: call_id.clone(),
                            content: message,
                            is_error: true,
                            metadata: IndexMap::new(),
                        }],
                        reasoning_content: None,
                        created_at: utc_now(),
                        metadata: IndexMap::new(),
                    };
                    engine
                        .getattr("history")?
                        .call_method1("append", (message_to_py(py, refused)?,))?;
                    append_synthetic_turn(
                        py,
                        engine,
                        MessageRole::User,
                        &corrective,
                        SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
                    )?;
                    engine.call_method1("forget_tool_name", (&call_id,))?;
                    engine.call_method0("_persist_snapshot").map(Bound::unbind)
                })?;
                await_py(driven_shared, persisting).await?;
                Python::attach(|py| {
                    let engine = held.bind(py);
                    warn(
                        py,
                        &format!(
                            "DIAG query.pre_dispatch_terminal_verify.vetoed run={} tenant={} turn={} tool={tool_name}",
                            run_id_of(engine)?,
                            cfg(engine)?.getattr("tenant_id")?.str()?,
                            turn_id_of(engine)?
                        ),
                    )
                })?;
                return Ok(());
            }
        }

        let dispatcher =
            Python::attach(|py| ensure_tool_dispatcher(py, held.bind(py).clone()))?;

        // The helper bag reaches the tool through one namespace. Without it
        // every tool that reads an adapter out of it fails for want of wiring.
        // The bag belongs to the host; nothing here builds or mutates it.
        let ctx = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let engine = held.bind(py);
            let metadata = PyDict::new(py);
            if let Ok(helpers) = engine.getattr("_helpers")
                && helpers.is_truthy().unwrap_or(false)
            {
                rehydrate_satisfied_from_history(py, helpers.clone(), engine.clone())?;
                metadata.set_item(loop_decisions::HELPERS_METADATA_KEY, &helpers)?;
                merge_run_metadata_into(metadata.clone(), helpers)?;
            }
            // The synthetic mark says WHICH scaffold this is, so a backend may
            // default a required field for the runtime's own last-resort answer
            // and never for a model-emitted one. Set last, so a forged envelope
            // cannot shadow it.
            if synthetic_recovery {
                metadata.set_item(SYNTHETIC_RECOVERY_METADATA_KEY, recovery_kind)?;
            }
            let config = cfg(engine)?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("tenant_id", config.getattr("tenant_id")?)?;
            kwargs.set_item("account_id", config.getattr("account_id")?)?;
            kwargs.set_item("run_id", config.getattr("run_id")?)?;
            kwargs.set_item("session_id", config.getattr("session_id")?)?;
            kwargs.set_item(
                "evidence_origin",
                engine.call_method0("_engine_evidence_origin")?,
            )?;
            kwargs.set_item("metadata", metadata)?;
            Ok(py
                .import("protocore.contracts.tools")?
                .getattr("ToolContext")?
                .call((), Some(&kwargs))?
                .unbind())
        })?;

        // The one place a run holding a tree slot gives it back around a
        // child's whole run. Every serial delegation await funnels through
        // here, so releasing at this one site covers them all; the parallel
        // branch releases around its own join and does not pass through.
        let permit = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
            let engine = held.bind(py);
            if !tool_is_delegation(engine.clone(), tool_call.bind(py).clone())? {
                return Ok(None);
            }
            let permit = resolve_subagent_tree_permit(py, engine.clone())?;
            Ok(if permit.bind(py).is_none() {
                None
            } else {
                Some(permit)
            })
        })?;
        // Released BEFORE the join. The loop below only buffers — it never
        // suspends into the caller during the join — so the only abnormal
        // exits are a cancellation or an error propagating out of the
        // dispatcher, and on those control never reaches the reacquire: the
        // slot is left released and the parent's own idempotent release
        // reconciles it, so teardown never blocks on a slot that may not be
        // free.
        if let Some(permit) = &permit {
            let releasing = Python::attach(|py| {
                permit
                    .bind(py)
                    .call_method0("release_while_waiting")
                    .map(Bound::unbind)
            })?;
            await_py(driven_shared, releasing).await?;
        }

        let mut intent: Option<Py<PyAny>> = None;
        let settlement = Python::attach(|py| -> PyResult<bool> {
            Ok(rc_snapshot(held.bind(py))?.intent_settlement_enabled)
        })?;
        if settlement {
            let existing = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let engine = held.bind(py);
                for item in engine.getattr("open_intents")?.try_iter()? {
                    let item = item?;
                    if item.getattr("tool_call_id")?.extract::<String>()? == call_id {
                        return Ok(item.unbind());
                    }
                }
                Ok(py.None())
            })?;
            let skip = Python::attach(|py| {
                py.import("protocore.runtime.intent")?
                    .call_method1("should_skip_never_replay", (existing.bind(py),))?
                    .is_truthy()
            })?;
            if skip {
                let envelope = Python::attach(|py| {
                    event(
                        py,
                        EventType::ToolResult,
                        &run_id_of(held.bind(py))?,
                        payload(vec![
                            ("tool_call_id", Value::from(call_id.clone())),
                            ("content", Value::from("interrupted")),
                            ("is_error", Value::Bool(true)),
                        ]),
                    )
                })?;
                emit(driven_shared, envelope).await?;
                return Ok(());
            }
            let committed = Python::attach(|py| -> PyResult<(Py<PyAny>, Option<Py<PyAny>>)> {
                let engine = held.bind(py);
                let existing = existing.bind(py);
                if !existing.is_none() {
                    return Ok((existing.clone().unbind(), None));
                }
                let kwargs = PyDict::new(py);
                kwargs.set_item("tool_name", &tool_name)?;
                kwargs.set_item("tool_call_id", &call_id)?;
                kwargs.set_item("rc", rc_of(engine)?)?;
                let fresh = py
                    .import("protocore.runtime.intent")?
                    .call_method("commit_intent", (), Some(&kwargs))?;
                if fresh.is_none() {
                    return Ok((py.None(), None));
                }
                let open = engine.getattr("open_intents")?;
                if !open.contains(&fresh)? {
                    open.call_method1("append", (&fresh,))?;
                    let envelope = event(
                        py,
                        EventType::IntentCommitted,
                        &run_id_of(engine)?,
                        match py_to_value(&fresh.call_method0("to_dict")?)? {
                            Value::Object(map) => map,
                            _ => Map::new(),
                        },
                    )?;
                    return Ok((fresh.unbind(), Some(envelope)));
                }
                Ok((fresh.unbind(), None))
            })?;
            let (committed_intent, envelope) = committed;
            if !Python::attach(|py| committed_intent.bind(py).is_none()) {
                intent = Some(committed_intent);
            }
            if let Some(envelope) = envelope {
                emit(driven_shared, envelope).await?;
            }
            let typed = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
                let engine = held.bind(py);
                if !rc_snapshot(engine)?.typed_hooks_enabled
                    || engine.getattr("typed_hook_registry")?.is_none()
                {
                    return Ok(None);
                }
                let hooked = PyDict::new(py);
                hooked.set_item("tool_name", &tool_name)?;
                hooked.set_item("arguments", tool_call.bind(py).getattr("arguments")?)?;
                Ok(Some(
                    py.import("protocore.runtime.correctness_bind")?
                        .call_method1("fire_typed_hook", (engine, "before_tool", hooked))?
                        .unbind(),
                ))
            })?;
            if let Some(fired) = typed {
                let envelope =
                    Python::attach(|py| -> PyResult<Py<PyAny>> {
                        Ok(fired.bind(py).get_item(1)?.unbind())
                    })?;
                if !Python::attach(|py| envelope.bind(py).is_none()) {
                    emit(driven_shared, envelope).await?;
                }
                let decision: String = Python::attach(|py| {
                    fired.bind(py).get_item(0)?.getattr("decision")?.extract()
                })?;
                if decision == "deny" {
                    return Ok(());
                }
                if decision == "require_approval" {
                    let persisting = Python::attach(|py| {
                        let engine = held.bind(py);
                        engine.call_method1("mark_pending_approval", (&call_id,))?;
                        engine.call_method0("_persist_snapshot").map(Bound::unbind)
                    })?;
                    await_py(driven_shared, persisting).await?;
                    let envelope = Python::attach(|py| {
                        let token = fired.bind(py).get_item(0)?.getattr("approval_token")?;
                        event(
                            py,
                            EventType::ToolCallPending,
                            &run_id_of(held.bind(py))?,
                            payload(vec![
                                ("tool_call_id", Value::from(call_id.clone())),
                                ("requires_approval", Value::Bool(true)),
                                ("approval_token", py_to_value(&token)?),
                            ]),
                        )
                    })?;
                    emit(driven_shared, envelope).await?;
                    return Ok(());
                }
            }
        }

        let (mut buffered, mut outcome) =
            run_dispatcher(driven_shared, &held, &dispatcher, &tool_call, &ctx, preapproved)
                .await?;

        if let Some(settled) = &intent
            && let Some(finished) = &outcome
            && !Python::attach(|py| finished.bind(py).getattr("approval_required")?.is_truthy())?
        {
            let envelopes = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
                let engine = held.bind(py);
                let content = finished.bind(py).getattr("content")?;
                let content: String = if content.is_truthy()? {
                    content.str()?.extract()?
                } else {
                    String::new()
                };
                let clipped: String = content.chars().take(200).collect();
                let intent_kwargs = PyDict::new(py);
                intent_kwargs.set_item("result", clipped)?;
                let intents = py.import("protocore.runtime.intent")?;
                intents.call_method("settle_intent", (settled.bind(py),), Some(&intent_kwargs))?;
                let bind = py.import("protocore.runtime.correctness_bind")?;
                bind.call_method1("persist_correctness", (engine,))?;
                let ok = !finished
                    .bind(py)
                    .getattr("is_error")
                    .map_or(Ok(false), |flag| flag.is_truthy())?;
                let hooked = PyDict::new(py);
                hooked.set_item("tool_name", &tool_name)?;
                hooked.set_item("ok", ok)?;
                let fired =
                    bind.call_method1("fire_typed_hook", (engine, "after_tool", hooked))?;
                let mut out: Vec<Py<PyAny>> = Vec::new();
                let hook_event = fired.get_item(1)?;
                if !hook_event.is_none() {
                    out.push(hook_event.unbind());
                }
                let usage_kwargs = PyDict::new(py);
                usage_kwargs.set_item("kind", "tool")?;
                usage_kwargs.set_item("input_tokens", 0_i64)?;
                usage_kwargs.set_item("output_tokens", 0_i64)?;
                usage_kwargs.set_item("success", ok)?;
                usage_kwargs.set_item(
                    "operation_id",
                    settled.bind(py).getattr("operation_id")?,
                )?;
                let usage =
                    bind.call_method("commit_usage", (engine,), Some(&usage_kwargs))?;
                if !usage.is_none() {
                    out.push(usage.unbind());
                }
                Ok(out)
            })?;
            for envelope in envelopes {
                emit(driven_shared, envelope).await?;
            }
        }

        if let Some(permit) = &permit {
            let taking = Python::attach(|py| {
                permit.bind(py).call_method0("reacquire").map(Bound::unbind)
            })?;
            await_py(driven_shared, taking).await?;
        }

        let Some(mut finished) = outcome.take() else {
            // Defensive: the dispatcher always ends with an outcome.
            Python::attach(|py| {
                warn(
                    py,
                    &format!("tool dispatcher returned no outcome for call_id={call_id}"),
                )
            })?;
            for envelope in buffered {
                emit(driven_shared, envelope).await?;
            }
            Python::attach(|py| -> PyResult<()> {
                held.bind(py).call_method1("forget_tool_name", (&call_id,))?;
                Ok(())
            })?;
            return Ok(());
        };

        // The approval gate is off for a surface whose isolation is the safety
        // boundary, so an approval verdict is answered by re-dispatching as
        // already approved and keeping the pending envelope off the wire.
        // Anything else buffered still goes out, so the hook fire is recorded.
        let downgrade = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            Ok(finished.bind(py).getattr("approval_required")?.is_truthy()?
                && !rc_snapshot(engine)?.approval_gate_web_enabled)
        })?;
        if downgrade {
            Python::attach(|py| {
                warn(
                    py,
                    &format!(
                        "approval.downgrade run={} tool={tool_name} reason='web_mode_default_off'",
                        run_id_of(held.bind(py))?
                    ),
                )
            })?;
            for envelope in std::mem::take(&mut buffered) {
                let pending = Python::attach(|py| -> PyResult<bool> {
                    let kind = envelope.bind(py).getattr("type")?;
                    let named: String = match kind.getattr("value") {
                        Ok(value) => value.str()?.extract()?,
                        Err(_) => kind.str()?.extract()?,
                    };
                    Ok(named == "tool_call_pending")
                })?;
                if pending {
                    continue;
                }
                emit(driven_shared, envelope).await?;
            }
            // The second pass is the one that actually runs the call, so it
            // gets the same release around the join as the first.
            if let Some(permit) = &permit {
                let releasing = Python::attach(|py| {
                    permit
                        .bind(py)
                        .call_method0("release_while_waiting")
                        .map(Bound::unbind)
                })?;
                await_py(driven_shared, releasing).await?;
            }
            let (again, second) =
                run_dispatcher(driven_shared, &held, &dispatcher, &tool_call, &ctx, true).await?;
            buffered = again;
            if let Some(permit) = &permit {
                let taking = Python::attach(|py| {
                    permit.bind(py).call_method0("reacquire").map(Bound::unbind)
                })?;
                await_py(driven_shared, taking).await?;
            }
            let Some(second) = second else {
                Python::attach(|py| {
                    warn(
                        py,
                        &format!(
                            "tool dispatcher returned no outcome on re-dispatch call_id={call_id}"
                        ),
                    )
                })?;
                for envelope in buffered {
                    emit(driven_shared, envelope).await?;
                }
                Python::attach(|py| -> PyResult<()> {
                    held.bind(py).call_method1("forget_tool_name", (&call_id,))?;
                    Ok(())
                })?;
                return Ok(());
            };
            finished = second;
        }

        if Python::attach(|py| finished.bind(py).getattr("approval_required")?.is_truthy())? {
            // The phase change and its persistence belong to the outer loop,
            // which owns what awaiting means.
            for envelope in buffered {
                emit(driven_shared, envelope).await?;
            }
            return Ok(());
        }

        let activated = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
            let engine = held.bind(py);
            activate_rules_from_tool(py, engine.clone(), tool_call.bind(py).clone())?;
            let pending = engine.getattr("_pending_rules_activated")?;
            if !pending.is_truthy()? {
                return Ok(None);
            }
            let paths = py_to_value(&pending)?;
            engine.setattr("_pending_rules_activated", PyList::empty(py))?;
            Ok(Some(event(
                py,
                EventType::RulesActivated,
                &run_id_of(engine)?,
                payload(vec![("paths", paths)]),
            )?))
        })?;
        if let Some(envelope) = activated {
            emit(driven_shared, envelope).await?;
        }

        // The body the byte reader sees, kept before any advisory annotation.
        // A warning is appended as free text, which makes the JSON the model
        // reads invalid, and the byte reader parses that JSON — so a real write
        // would become invisible and the tracked size would freeze.
        let byte_result_content: Py<PyAny> =
            Python::attach(|py| finished.bind(py).getattr("content").map(Bound::unbind))?;

        // Two advisory caps, both warn-only: neither ever changes whether the
        // dispatch succeeded.
        let started = Python::attach(|py| {
            let kwargs = PyDict::new(py);
            kwargs.set_item("ctx", ctx.bind(py))?;
            kwargs.set_item("tool_name", &tool_name)?;
            py.import("protocore.runtime.tool_dispatch")?
                .call_method("_record_tool_call_soft_cap_warning", (), Some(&kwargs))
                .map(Bound::unbind)
        })?;
        let per_tool_warning = await_py(driven_shared, started).await?;

        // Ledgered from the dispatch rather than read back out of the
        // transcript, because compaction rewrites the turn and drops the names.
        Python::attach(|py| -> PyResult<()> {
            let engine = held.bind(py);
            let ok = !finished.bind(py).getattr("is_error")?.is_truthy()?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("ok", ok)?;
            engine.call_method("record_tool_call", (&tool_name,), Some(&kwargs))?;
            Ok(())
        })?;

        if !Python::attach(|py| per_tool_warning.bind(py).is_none()) {
            let annotated = Python::attach(|py| -> PyResult<(Py<PyAny>, Vec<Py<PyAny>>)> {
                let dispatch = py.import("protocore.runtime.tool_dispatch")?;
                let warning = per_tool_warning.bind(py);
                let content = dispatch.call_method1(
                    "_append_soft_cap_warning_to_content",
                    (finished.bind(py).getattr("content")?, warning),
                )?;
                let declared = finished.bind(py).getattr("metadata")?;
                let declared = if declared.is_truthy()? {
                    py.get_type::<PyDict>().call1((declared,))?
                } else {
                    PyDict::new(py).into_any()
                };
                let metadata = dispatch
                    .call_method1("_merge_soft_cap_warning_metadata", (declared, warning))?;
                let kwargs = PyDict::new(py);
                kwargs.set_item("content", &content)?;
                kwargs.set_item("metadata", &metadata)?;
                let updated = py
                    .import("dataclasses")?
                    .call_method("replace", (finished.bind(py),), Some(&kwargs))?;
                let mut rewritten: Vec<Py<PyAny>> = Vec::new();
                for envelope in &buffered {
                    let kwargs = PyDict::new(py);
                    kwargs.set_item("warning", warning)?;
                    kwargs.set_item("content", &content)?;
                    kwargs.set_item("metadata", &metadata)?;
                    rewritten.push(
                        dispatch
                            .call_method(
                                "_annotate_tool_result_event",
                                (envelope.bind(py),),
                                Some(&kwargs),
                            )?
                            .unbind(),
                    );
                }
                Ok((updated.unbind(), rewritten))
            })?;
            finished = annotated.0;
            buffered = annotated.1;
        }

        // The one place the evidence ledger is written, before anything is put
        // on the wire or in the transcript.
        buffered = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
            let rewritten = rewrite_deferred_tool_result_events(
                py,
                PyList::new(
                    py,
                    buffered.iter().map(|item| item.bind(py)).collect::<Vec<_>>(),
                )?
                .into_any(),
                finished.bind(py).clone(),
            )?;
            rewritten
                .bind(py)
                .try_iter()?
                .map(|item| item.map(Bound::unbind))
                .collect()
        })?;
        for envelope in std::mem::take(&mut buffered) {
            emit(driven_shared, envelope).await?;
        }

        let persisting = Python::attach(|py| {
            let engine = held.bind(py);
            let call = tool_call.bind(py);
            let outcome = finished.bind(py);
            let is_error = outcome.getattr("is_error")?.is_truthy()?;
            if !is_error {
                record_chunk_write_success(engine.clone(), call.clone())?;
            }
            // Fed the ORIGINAL body, not the annotated one: the annotation is
            // free text and would make the parse fail, hiding a real write from
            // the convergence driver.
            let kwargs = PyDict::new(py);
            kwargs.set_item("is_error", is_error)?;
            kwargs.set_item("keep_truncated", keep_truncated_tail)?;
            py.import("protocore.runtime.longfile_convergence")?.call_method(
                "observe_tool_result",
                (engine, call, byte_result_content.bind(py)),
                Some(&kwargs),
            )?;
            // Fed the annotated body, because the failure reason quotes what
            // the model saw, warnings and all.
            let kwargs = PyDict::new(py);
            kwargs.set_item("is_error", is_error)?;
            py.import("protocore.runtime.run_tool_preconditions")?.call_method(
                "observe_tool_result",
                (engine, call, outcome.getattr("content")?),
                Some(&kwargs),
            )?;
            // Fed the metadata, into which the annotation merges rather than
            // replacing, so a tool's own declaration survives a warned turn.
            py.import("protocore.runtime.pending_reads")?.call_method(
                "observe_tool_result",
                (engine, call, outcome.getattr("metadata")?),
                Some(&kwargs),
            )?;

            let metadata: IndexMap<String, Value> =
                match py_to_value(&outcome.getattr("metadata")?)? {
                    Value::Object(map) => map.into_iter().collect(),
                    _ => IndexMap::new(),
                };
            let result = Message {
                role: MessageRole::Tool,
                content_blocks: vec![ContentBlock::ToolResult {
                    tool_call_id: call_id.clone(),
                    content: tool_result_content_with_finalization_hint(outcome.clone())?,
                    is_error,
                    metadata,
                }],
                reasoning_content: None,
                created_at: utc_now(),
                metadata: IndexMap::new(),
            };
            engine
                .getattr("history")?
                .call_method1("append", (message_to_py(py, result)?,))?;
            let corrective =
                circuit_breaker_track_and_maybe_trip(py, engine.clone(), call.clone(), outcome.clone())?;
            if !corrective.bind(py).is_none() {
                append_synthetic_turn(
                    py,
                    engine,
                    MessageRole::User,
                    &corrective.bind(py).extract::<String>()?,
                    SYNTHETIC_RECOVERY_CIRCUIT_BREAKER,
                )?;
            }
            engine.call_method1("forget_tool_name", (&call_id,))?;
            engine.call_method0("_persist_snapshot").map(Bound::unbind)
        })?;
        await_py(driven_shared, persisting).await?;
        Ok(())
    }
}

#[pyfunction]
#[pyo3(name = "_dispatch_tool")]
#[pyo3(signature = (engine, tool_call, *, preapproved=false, synthetic_recovery=false, synthetic_recovery_kind=None, keep_truncated_tail=false))]
fn dispatch_tool(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    preapproved: bool,
    synthetic_recovery: bool,
    synthetic_recovery_kind: Option<String>,
    keep_truncated_tail: bool,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let tool_call = tool_call.unbind();
    let recovery_kind = synthetic_recovery_kind
        .unwrap_or_else(|| SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL.to_string());
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        drive_dispatch_tool(
            &driven_shared,
            &held,
            &tool_call,
            preapproved,
            synthetic_recovery,
            &recovery_kind,
            keep_truncated_tail,
        )
        .await
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

// ---------------------------------------------------------------------------
// synthetic writes the runtime dispatches on the model's behalf
// ---------------------------------------------------------------------------

/// Build a call the runtime makes itself, and pair it in the transcript first.
///
/// The dispatch appends only the tool RESULT, so the matching assistant
/// tool_use has to be in the transcript before it runs or the result is an
/// orphan. The turn carries the scaffold mark, so the synthetic round is
/// recognisable as runtime scaffolding rather than something the model said.
fn synthetic_write_call(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    call_id: &str,
    name: &str,
    arguments: &Bound<'_, PyDict>,
    recovery_kind: &str,
) -> PyResult<Py<PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("id", call_id)?;
    kwargs.set_item("name", name)?;
    kwargs.set_item("arguments", arguments)?;
    let call = py
        .import("protocore.contracts.types")?
        .getattr("ToolCall")?
        .call((), Some(&kwargs))?;
    engine.call_method1("remember_tool_name", (call_id, name))?;
    let dumped = PyDict::new(py);
    dumped.set_item("ensure_ascii", false)?;
    let arguments_json: String = py
        .import("json")?
        .call_method("dumps", (arguments,), Some(&dumped))?
        .extract()?;
    let mut metadata: IndexMap<String, Value> = IndexMap::new();
    metadata.insert(
        SYNTHETIC_RECOVERY_METADATA_KEY.to_string(),
        Value::from(recovery_kind),
    );
    let turn = Message {
        role: MessageRole::Assistant,
        content_blocks: vec![ContentBlock::ToolUse {
            tool_call_id: call_id.to_string(),
            name: name.to_string(),
            arguments_json,
        }],
        reasoning_content: None,
        created_at: utc_now(),
        metadata,
    };
    engine
        .getattr("history")?
        .call_method1("append", (message_to_py(py, turn)?,))?;
    Ok(call.unbind())
}

/// The envelope a synthetic round announces itself with.
fn same_state_change(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    reason: &str,
) -> PyResult<Py<PyAny>> {
    let state = engine.getattr("state")?;
    emit_state_change(py, engine.clone(), state.clone(), state, reason)
}

/// Land a truncated write's recovered partial on disk.
///
/// A truncated write carried a valid partial body that the stream parser
/// recovered. Dispatching that partial as a clean synthetic write is what puts
/// the bytes on disk and under byte tracking, after which the convergence
/// driver can engage on the real target; discarding it lands nothing and
/// leaves the driver inert on a file that never grew.
///
/// The salvage reuses the model's OWN tool name, because the declared
/// operation IS the write semantics: a whole-file write replaces from scratch,
/// so re-emitting a truncated one after a chunk landed overwrites rather than
/// duplicates the prefix, and an append continues, so rewriting it as a
/// whole-file write would destroy content written by another route. Inferring
/// the operation from the file's size on disk corrupts both shapes.
#[pyfunction]
#[pyo3(name = "_salvage_truncated_write_to_disk")]
fn salvage_truncated_write_to_disk(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    salvaged_content: String,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let tool_call = tool_call.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let prepared = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
            let engine = held.bind(py);
            let call = tool_call.bind(py);
            let state_path = truncated_call_state_path_py(call.clone())?;
            let Some(state_path) = state_path else {
                // Defensive: the caller's classifier already requires a
                // resolvable path, so this never fires — but never dispatch a
                // write without one.
                return Ok(None);
            };
            let salvage_name: String = call.getattr("name")?.extract()?;
            // A per-run counter keeps the id unique across several salvages in
            // one run: the turn advances per assistant round, not per salvage,
            // so two in one round would collide on a turn-derived id and the
            // outbound pairing repair would drop the later one.
            let seq: i64 = engine.getattr("_longfile_salvage_seq")?.extract()?;
            engine.setattr("_longfile_salvage_seq", seq + 1)?;
            let call_id = format!(
                "toolu-longfile-salvage-{}-{}",
                run_id_of(engine)?,
                seq + 1
            );
            let arguments = PyDict::new(py);
            arguments.set_item("path", &state_path)?;
            arguments.set_item("content", &salvaged_content)?;
            let salvage_call = synthetic_write_call(
                py,
                engine,
                &call_id,
                &salvage_name,
                &arguments,
                SYNTHETIC_RECOVERY_LONGFILE_SALVAGE,
            )?;
            // The truncation latch and the active-path handoff are set BEFORE
            // the dispatch, so the snapshot the dispatch persists carries them
            // atomically with the bytes.
            py.import("protocore.runtime.longfile_convergence")?
                .call_method1("note_truncated_mutation", (engine, &state_path))?;
            // The truncated-tail flag is pre-set too, and the dispatch is told
            // to keep it: the in-dispatch persist then captures the flag as
            // set, closing the window where a kill between two persists
            // resumes on a half-file that reads as complete and seals early.
            engine.setattr("_longfile_last_mutation_truncated", true)?;
            let announced = PyDict::new(py);
            announced.set_item("call", salvage_call)?;
            announced.set_item(
                "event",
                same_state_change(py, engine, "longfile_truncation_salvaged_write")?,
            )?;
            Ok(Some(announced.into_any().unbind()))
        })?;
        let Some(prepared) = prepared else {
            return Ok(());
        };
        let (salvage_call, announced) = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
            let prepared = prepared.bind(py);
            Ok((
                prepared.get_item("call")?.unbind(),
                prepared.get_item("event")?.unbind(),
            ))
        })?;
        emit(&driven_shared, announced).await?;
        drive_dispatch_tool(
            &driven_shared,
            &held,
            &salvage_call,
            true,
            true,
            SYNTHETIC_RECOVERY_LONGFILE_SALVAGE,
            true,
        )
        .await?;
        // Re-asserted after the dispatch. The synthetic write lands the
        // recovered FIRST chunk, which a successful landing normally reads as
        // a clean write and clears the flag on; keeping it set is what keeps
        // the next forced action a continue rather than a seal. This does not
        // wedge the run: a genuinely clean append later clears it again, so
        // the seal stays reachable. Last mutation of the flag this turn, and
        // persisted, so a resume elsewhere sees the re-set rather than the
        // value the in-dispatch persist captured.
        let persisting = Python::attach(|py| {
            let engine = held.bind(py);
            engine.setattr("_longfile_last_mutation_truncated", true)?;
            engine.call_method0("_persist_snapshot").map(Bound::unbind)
        })?;
        await_py(&driven_shared, persisting).await?;
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Seal a truncation-gated file the run is about to leave unsealed.
///
/// The exhaustion seal covers a run that ran out of budget. A run can also
/// finish because the model chose to — it called the run-terminal tool, or
/// stopped on prose — leaving a file that was recovered from a truncation
/// with chunks appended and nothing to close it. This dispatches the seal at
/// both voluntary seams, with no model call and no extra turn.
///
/// Nothing here fires for an ordinary run: the decision already gates on the
/// truncation latch, on the file not already being sealed, on the empty and
/// below-floor guard, and on the forced budget. A one-shot latch caps it to
/// once per run, and the seal is charged against that budget.
///
/// A run whose tenant does not carry the sealing tool at all is skipped in
/// silence — it simply cannot be sealed this way, and completes as it would
/// have without the attempt.
#[pyfunction]
#[pyo3(name = "_maybe_seal_longfile_at_voluntary_finish")]
fn maybe_seal_longfile_at_voluntary_finish(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let prepared = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
            let engine = held.bind(py);
            if engine.getattr("_longfile_voluntary_seal_used")?.is_truthy()? {
                return Ok(None);
            }
            let longfile = py.import("protocore.runtime.longfile_convergence")?;
            if !longfile
                .call_method1("terminal_seal_required", (engine,))?
                .is_truthy()?
            {
                return Ok(None);
            }
            // Once the wind-down's terminal-only latch is in force the only
            // allowed dispatch is the resolved terminal tool, which the sealing
            // tool is not. Attempting the seal anyway would fire every
            // seal-related side effect — the budget charge, the one-shot latch,
            // the synthetic tool_use in the transcript — and leave the file
            // unsealed regardless. Skip cleanly so the deadline path can drive
            // the model to its terminal tool and complete.
            if terminal_only_enforced(py, engine.clone())? {
                warn(
                    py,
                    &format!(
                        "DIAG query.longfile_seal.skipped_terminal_only run={} tenant={} path={}",
                        run_id_of(engine)?,
                        cfg(engine)?.getattr("tenant_id")?.str()?,
                        engine.getattr("_longfile_active_path")?.str()?
                    ),
                )?;
                return Ok(None);
            }
            let path = engine.getattr("_longfile_active_path")?;
            if !path.is_truthy()? {
                // Defensive: a required seal implies a gated active path, but
                // never dispatch a seal without a concrete target.
                return Ok(None);
            }
            let path: String = path.extract()?;
            // The sealing tool has to be advertised on this run's surface.
            if engine
                .getattr("tools")?
                .call_method1("get", ("FinalizeFile",))?
                .is_none()
            {
                return Ok(None);
            }
            engine.setattr("_longfile_voluntary_seal_used", true)?;
            let seq: i64 = engine.getattr("_longfile_salvage_seq")?.extract()?;
            engine.setattr("_longfile_salvage_seq", seq + 1)?;
            let call_id =
                format!("toolu-longfile-seal-{}-{}", run_id_of(engine)?, seq + 1);
            let arguments = PyDict::new(py);
            arguments.set_item("path", &path)?;
            let seal_call = synthetic_write_call(
                py,
                engine,
                &call_id,
                "FinalizeFile",
                &arguments,
                SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL,
            )?;
            // Charged against the forced budget so a run that already spent it
            // on the stall driver does not seal twice; the accounting stays
            // honest alongside the one-shot latch above.
            longfile.call_method1("commit_forced_finalize", (engine,))?;
            let announced = PyDict::new(py);
            announced.set_item("call", seal_call)?;
            announced.set_item(
                "event",
                same_state_change(py, engine, "longfile_terminal_seal_voluntary_finish")?,
            )?;
            Ok(Some(announced.into_any().unbind()))
        })?;
        let Some(prepared) = prepared else {
            return Ok(());
        };
        let (seal_call, announced) = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
            let prepared = prepared.bind(py);
            Ok((
                prepared.get_item("call")?.unbind(),
                prepared.get_item("event")?.unbind(),
            ))
        })?;
        emit(&driven_shared, announced).await?;
        drive_dispatch_tool(
            &driven_shared,
            &held,
            &seal_call,
            true,
            true,
            SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL,
            false,
        )
        .await?;
        // The dispatch already persisted the sealed state. Persisted once more
        // so the one-shot latch set before it is durable for a resume
        // elsewhere even when the dispatch itself did nothing.
        let persisting = Python::attach(|py| {
            held.bind(py)
                .call_method0("_persist_snapshot")
                .map(Bound::unbind)
        })?;
        await_py(&driven_shared, persisting).await?;
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Advance the stall clock at a turn boundary, and force the next tool if the
/// file has stopped growing.
///
/// Called once at every completed assistant turn, on both the tool-call seam
/// and the prose seam. It advances the clock — a turn that added no bytes
/// makes the file one turn more stalled — asks the decision module whether the
/// next tool should be forced, and if it should, appends the continue message
/// anchored on the tail already on disk, records the forced choice for the
/// next stream, charges the round against the budget for its kind and
/// persists.
///
/// Yields its envelopes and then a final flag: true when an action was forced,
/// which the caller reads as "open the forced stream now". A disabled driver,
/// a file that is still growing, or a spent budget all yield false and change
/// nothing.
#[pyfunction]
#[pyo3(name = "_maybe_drive_longfile_convergence")]
fn maybe_drive_longfile_convergence(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        // The driver forces the next stream's tool choice to an append or a
        // seal, neither of which is the resolved terminal tool. Once the
        // wind-down's terminal-only latch is in force the forced choice would
        // surface as a refusal on the next dispatch, having already charged the
        // budget, appended the continue message, persisted, and burned a model
        // turn. Bail before those side effects; the clock still advances, so
        // the bookkeeping stays honest.
        let enforced = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            if !terminal_only_enforced(py, engine.clone())? {
                return Ok(false);
            }
            py.import("protocore.runtime.longfile_convergence")?
                .call_method1("register_completed_turn", (engine,))?;
            warn(
                py,
                &format!(
                    "DIAG query.longfile_convergence.skipped_terminal_only run={} tenant={}",
                    run_id_of(engine)?,
                    cfg(engine)?.getattr("tenant_id")?.str()?
                ),
            )?;
            Ok(true)
        })?;
        if enforced {
            let flag = Python::attach(|py| false.into_pyobject(py).map(|v| v.to_owned().into_any().unbind()))?;
            emit(&driven_shared, flag).await?;
            return Ok(());
        }
        let forced: Option<String> = Python::attach(|py| -> PyResult<Option<String>> {
            let engine = held.bind(py);
            let longfile = py.import("protocore.runtime.longfile_convergence")?;
            longfile.call_method1("register_completed_turn", (engine,))?;
            longfile
                .call_method1("decide_next_forced_tool", (engine,))?
                .extract()
        })?;
        let Some(forced) = forced else {
            let flag = Python::attach(|py| false.into_pyobject(py).map(|v| v.to_owned().into_any().unbind()))?;
            emit(&driven_shared, flag).await?;
            return Ok(());
        };
        // The continue message says the file is INCOMPLETE and anchors on the
        // tail already written — never that what is there is safe. The forced
        // choice below is the active ingredient; the message is the hint.
        let persisting = Python::attach(|py| {
            let engine = held.bind(py);
            let longfile = py.import("protocore.runtime.longfile_convergence")?;
            let continue_text: String = longfile
                .call_method1("build_continue_message", (engine,))?
                .extract()?;
            append_synthetic_turn(
                py,
                engine,
                MessageRole::User,
                &continue_text,
                SYNTHETIC_RECOVERY_LONGFILE_CONTINUE,
            )?;
            longfile.call_method1("set_force_next_tool", (engine, &forced))?;
            if forced == "AppendFile" {
                longfile.call_method1("commit_forced_append", (engine,))?;
            } else {
                longfile.call_method1("commit_forced_finalize", (engine,))?;
            }
            engine.call_method0("_persist_snapshot").map(Bound::unbind)
        })?;
        await_py(&driven_shared, persisting).await?;
        let announced = Python::attach(|py| {
            same_state_change(
                py,
                held.bind(py),
                if forced == "AppendFile" {
                    "longfile_forced_append"
                } else {
                    "longfile_forced_finalize"
                },
            )
        })?;
        emit(&driven_shared, announced).await?;
        let flag = Python::attach(|py| true.into_pyobject(py).map(|v| v.to_owned().into_any().unbind()))?;
        emit(&driven_shared, flag).await?;
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Execute one call that was pending approval and has now been approved.
///
/// Approval is recorded outside the runtime, after the run has already
/// returned awaiting it. This route checks that the call being resumed is
/// exactly the one the transcript is waiting on, skips only the pre-tool gate
/// for that one id, and then takes the ordinary dispatch path so the real
/// result lands in the transcript before the run completes.
///
/// A replay is idempotent: a call whose result is already in the transcript is
/// not run again and appends nothing.
#[pyfunction]
fn resume_approved_tool(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let tool_call = tool_call.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let call_id: String =
            Python::attach(|py| tool_call.bind(py).getattr("id")?.extract())?;
        let replayed = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            if !history_has_tool_result(engine.clone(), &call_id)? {
                return Ok(false);
            }
            engine.call_method1("clear_pending_approval", (&call_id,))?;
            Ok(true)
        })?;
        if replayed {
            return Ok(());
        }
        Python::attach(|py| {
            assert_history_has_matching_pending_tool_use(
                py,
                held.bind(py).clone(),
                tool_call.bind(py).clone(),
            )
        })?;
        let resuming = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
            let engine = held.bind(py);
            let awaiting = loop_state(py, "AWAITING")?;
            if !engine.getattr("state")?.is(awaiting.bind(py)) {
                return Ok(None);
            }
            engine.call_method1("transition_to", (loop_state(py, "RUNNING")?,))?;
            Ok(Some(
                engine.call_method0("_persist_snapshot")?.unbind(),
            ))
        })?;
        if let Some(resuming) = resuming {
            await_py(&driven_shared, resuming).await?;
        }
        drive_dispatch_tool(
            &driven_shared,
            &held,
            &tool_call,
            true,
            false,
            SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL,
            false,
        )
        .await?;
        let announced = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let engine = held.bind(py);
            engine.call_method1("clear_pending_approval", (&call_id,))?;
            event(
                py,
                EventType::MessageStop,
                &run_id_of(engine)?,
                payload(vec![
                    ("turn_id", Value::from(turn_id_of(engine)?)),
                    ("stop_reason", Value::from("tool_use")),
                    (
                        "tokens_used",
                        py_to_value(&tokens_used_payload(py, engine.clone())?.into_bound(py))?,
                    ),
                    (
                        "cache_hit_rate",
                        py_to_value(
                            &engine
                                .getattr("total_usage")?
                                .call_method0("this_turn_cache_hit_rate")?,
                        )?,
                    ),
                ]),
            )
        })?;
        emit(&driven_shared, announced).await?;
        let completing = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
            let engine = held.bind(py);
            if engine.getattr("is_terminal")?.is_truthy()? {
                return Ok(None);
            }
            engine.call_method1("transition_to", (loop_state(py, "COMPLETED")?,))?;
            Ok(Some(engine.call_method0("_persist_snapshot")?.unbind()))
        })?;
        if let Some(completing) = completing {
            await_py(&driven_shared, completing).await?;
        }
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Re-apply one call's state transitions in transcript order.
///
/// A parallel round executes its calls in whatever order they finish, then
/// puts the helper bag back where it was and walks the results again in the
/// order the model asked for them. This is one step of that walk, and it
/// delegates to the same dispatcher entry points the serial path runs, so the
/// cap and satisfaction rules stay defined in one place.
///
/// Returns the transcript-correct outcome, which is not always the one the
/// gather produced: when concurrent calls hit an error cap in completion
/// order, the replay can surface a different error for this call. The caller
/// has to use what comes back for both the envelope text and the transcript.
#[pyfunction]
#[pyo3(name = "_replay_dispatcher_helper_state")]
fn replay_dispatcher_helper_state(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    outcome: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    if outcome.is_none() || outcome.getattr("approval_required")?.is_truthy()? {
        return Ok(outcome.unbind());
    }
    // A gathered call defers admitting its evidence so the ledger follows the
    // order the model asked in rather than the order the tools finished. This
    // is the replay's first transition: a refused admission becomes an
    // ordinary failure before any error streak, dependency, transcript,
    // envelope or snapshot can read it as a success.
    let outcome = ingest_tool_evidence(py, engine.clone(), outcome)?;
    let outcome = outcome.bind(py).clone();
    let helpers = engine.getattr("_helpers").ok();
    let Some(helpers) = helpers else {
        return Ok(outcome.unbind());
    };
    if !helpers.is_instance_of::<PyDict>() {
        return Ok(outcome.unbind());
    }
    let dispatch = py.import("protocore.runtime.tool_dispatch")?;
    let dispatcher = dispatch.getattr("ToolDispatcher")?;
    let config = cfg(&engine)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("tenant_id", config.getattr("tenant_id")?)?;
    kwargs.set_item("account_id", config.getattr("account_id")?)?;
    kwargs.set_item("run_id", config.getattr("run_id")?)?;
    kwargs.set_item("session_id", config.getattr("session_id")?)?;
    kwargs.set_item(
        "evidence_origin",
        engine.call_method0("_engine_evidence_origin")?,
    )?;
    kwargs.set_item("metadata", build_replay_metadata(py, engine.clone())?)?;
    let ctx = py
        .import("protocore.contracts.tools")?
        .getattr("ToolContext")?
        .call((), Some(&kwargs))?;

    let tool_name: String = tool_call.getattr("name")?.extract()?;
    let success = outcome.getattr("success")?.is_truthy()?;
    // The gather that executed this call finished in tool order; the replay is
    // where transcript order is re-established, so it is where the ordinal is
    // taken. The cumulative soft cap counts the call here, once, for the same
    // reason — the concurrent pass did not count it, because the counter was
    // restored to its pre-gather value.
    let recorded = PyDict::new(py);
    recorded.set_item("ok", success)?;
    engine.call_method("record_tool_call", (&tool_name,), Some(&recorded))?;

    if success {
        dispatcher.call_method1("_reset_consecutive_error_streak", (&ctx,))?;
        let tool = engine.getattr("tools")?.call_method1("get", (&tool_name,))?;
        if !tool.is_none() {
            let kwargs = PyDict::new(py);
            kwargs.set_item("tool", tool)?;
            kwargs.set_item("tool_name", &tool_name)?;
            kwargs.set_item("arguments", tool_call.getattr("arguments")?)?;
            kwargs.set_item("ctx", &ctx)?;
            dispatcher.call_method("_record_precondition_satisfaction", (), Some(&kwargs))?;
        }
        return Ok(outcome.unbind());
    }

    // The failure replays the cap from the ORIGINAL pre-rewrite pair, so the
    // restored helper state matches the serial path even when the gathered
    // dispatch had already hit the cap on its own.
    let metadata = outcome.getattr("metadata")?;
    let read = |key: &str| -> PyResult<Py<PyAny>> {
        if metadata.is_truthy()?
            && let Ok(value) = metadata.call_method1("get", (key,))
        {
            return Ok(value.unbind());
        }
        Ok(py.None())
    };
    let raw_kind = read(DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY)?;
    let raw_message = read(DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY)?;
    let kinds = dispatch.getattr("DispatchErrorKind")?;
    let mut kind: Option<Py<PyAny>> = None;
    if let Ok(named) = raw_kind.bind(py).extract::<String>()
        && let Ok(resolved) = kinds.call1((named,))
    {
        kind = Some(resolved.unbind());
    }
    let kind = match kind {
        Some(kind) => kind,
        None => {
            let declared = outcome.getattr("error_kind")?;
            if declared.is_none() {
                kinds.getattr("execution")?.unbind()
            } else {
                declared.unbind()
            }
        }
    };
    let message = if raw_message.bind(py).is_instance_of::<PyString>() {
        raw_message.bind(py).clone()
    } else {
        outcome.getattr("content")?
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("emit_diagnostics", false)?;
    let capped = dispatcher.call_method(
        "_apply_consecutive_error_cap",
        (&ctx, &tool_name, kind, message),
        Some(&kwargs),
    )?;
    let final_kind = capped.get_item(0)?;
    let final_message = capped.get_item(1)?;
    // The dispatcher has already run its post-tool hook against the surfaced
    // output. The replay owns transcript-order helper state, but it must not
    // undo a redaction or any other change that hook made.
    if read(DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY)?
        .bind(py)
        .is_truthy()?
    {
        return Ok(outcome.unbind());
    }
    if final_kind.eq(outcome.getattr("error_kind")?)? && final_message.eq(outcome.getattr("content")?)? {
        return Ok(outcome.unbind());
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("content", final_message)?;
    kwargs.set_item("is_error", true)?;
    kwargs.set_item("error_kind", final_kind)?;
    Ok(py
        .import("dataclasses")?
        .call_method("replace", (outcome,), Some(&kwargs))?
        .unbind())
}

// ---------------------------------------------------------------------------
// one provider stream
// ---------------------------------------------------------------------------

/// What one streaming attempt accumulated.
///
/// Owned by the assistant-message loop and mutated by the stream driver, so
/// the loop can branch on the finish reason and the calls once the stream is
/// over. Internal — never handed to a reader.
///
/// The text and the reasoning are kept as fragment lists and joined once on
/// read. Appending to a string per delta is quadratic over the buffer, and a
/// large generated file arrives as thousands of tiny deltas: that turned the
/// consumer into a quadratic stretch of CPU on the one event loop, which
/// starved a neighbouring run's socket read and reported a stall that was not
/// one. Both buffers are write-only until the stream ends, so deferring the
/// join changes nothing anybody can observe.
#[pyclass(name = "_StreamAttemptResult", module = "protocore.runtime.query")]
pub(crate) struct StreamAttemptResult {
    #[pyo3(get, set)]
    finish_reason: Option<String>,
    #[pyo3(get)]
    tool_calls: Py<PyList>,
    /// Where the live stream cut this message's prose into a collapsed leading
    /// narration and the answer behind it — an offset into the text, 0 when
    /// nothing was split. Recorded by the stream so the durable blocks are
    /// built from the SAME decision the reader already saw, never from a
    /// second reading of the finished text.
    #[pyo3(get, set)]
    narration_prefix_chars: i64,
    text_fragments: Vec<String>,
    reasoning_fragments: Vec<String>,
}

#[pymethods]
impl StreamAttemptResult {
    #[new]
    fn new(py: Python<'_>) -> PyResult<Self> {
        Ok(Self {
            finish_reason: None,
            tool_calls: PyList::empty(py).unbind(),
            narration_prefix_chars: 0,
            text_fragments: Vec::new(),
            reasoning_fragments: Vec::new(),
        })
    }

    fn append_text(&mut self, fragment: &str) {
        if !fragment.is_empty() {
            self.text_fragments.push(fragment.to_string());
        }
    }

    fn append_reasoning(&mut self, fragment: &str) {
        if !fragment.is_empty() {
            self.reasoning_fragments.push(fragment.to_string());
        }
    }

    #[getter]
    fn text_buffer(&self) -> String {
        self.text_fragments.concat()
    }

    #[getter]
    fn reasoning_buffer(&self) -> String {
        self.reasoning_fragments.concat()
    }
}

/// Release the buffered head, splitting it once the verdict is in.
///
/// With `complete` a verdict is always available, so this is what every
/// block-closing path calls and no buffered text can be stranded. Mid-stream
/// it returns nothing while the run of narration can still grow. It leaves the
/// open block kind alone: on a split it closes the narration block and opens
/// the answer block itself, so the caller's own stop still closes exactly one
/// open text block.
#[allow(clippy::too_many_arguments)]
fn pending_head_events(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    result: &Bound<'_, PyAny>,
    head_buffer: &mut Option<String>,
    block_idx: &mut i64,
    tool_interleaved: bool,
    complete: bool,
) -> PyResult<Vec<Py<PyAny>>> {
    let mut out: Vec<Py<PyAny>> = Vec::new();
    let Some(held) = head_buffer.clone() else {
        return Ok(out);
    };
    let rc = rc_snapshot(engine)?;
    let Some((narration, answer)) =
        loop_decisions::settled_narration_split(&rc, &held, complete)
    else {
        return Ok(out);
    };
    *head_buffer = None;
    let run_id = run_id_of(engine)?;
    let turn_id = turn_id_of(engine)?;
    let deltas = |text: &str, idx: i64| -> PyResult<Vec<Py<PyAny>>> {
        let delta = ProviderDelta {
            kind: ProviderDeltaKind::Text,
            content: Some(text.to_string()),
            ..ProviderDelta::default()
        };
        delta_bridge::delta_to_turn_events(&delta, &run_id, &turn_id, idx)
            .into_iter()
            .map(|envelope| turn_event_to_py(py, envelope))
            .collect()
    };
    if !narration.is_empty() {
        out.extend(deltas(&narration, *block_idx)?);
        out.push(block_boundary(
            py,
            engine,
            EventType::ContentBlockStop,
            *block_idx,
            None,
            ProviderDeltaKind::Text,
            tool_interleaved,
            true,
        )?);
        *block_idx = engine.call_method0("next_block_idx")?.extract()?;
        out.push(block_boundary(
            py,
            engine,
            EventType::ContentBlockStart,
            *block_idx,
            Some(ProviderDeltaKind::Text),
            ProviderDeltaKind::Text,
            tool_interleaved,
            false,
        )?);
        // The durable blocks are built from this number, so the transcript and
        // the wire carry one decision rather than two readings of the same text.
        result.setattr(
            "narration_prefix_chars",
            i64::try_from(narration.chars().count()).unwrap_or(0),
        )?;
    }
    if !answer.is_empty() {
        out.extend(deltas(&answer, *block_idx)?);
    }
    Ok(out)
}

/// One end of a content block, carrying where it belongs in the reader's prose.
#[allow(clippy::too_many_arguments)]
fn block_boundary(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    kind: EventType,
    block_idx: i64,
    opening: Option<ProviderDeltaKind>,
    visible_as: ProviderDeltaKind,
    tool_interleaved: bool,
    narration_prefix: bool,
) -> PyResult<Py<PyAny>> {
    let visibility =
        loop_decisions::content_block_visibility(visible_as, tool_interleaved, narration_prefix);
    let mut fields = vec![
        ("turn_id", Value::from(turn_id_of(engine)?)),
        ("block_idx", Value::from(block_idx)),
    ];
    if let Some(opening) = opening {
        fields.push(("kind", Value::from(delta_kind_name(opening))));
    }
    fields.push(("visibility", Value::from(visibility_name(visibility))));
    event(py, kind, &run_id_of(engine)?, payload(fields))
}

/// The wire name of a delta kind.
fn delta_kind_name(kind: ProviderDeltaKind) -> &'static str {
    match kind {
        ProviderDeltaKind::Text => "text",
        ProviderDeltaKind::Thinking => "thinking",
        ProviderDeltaKind::Progress => "progress",
        ProviderDeltaKind::ToolUseStart => "tool_use_start",
        ProviderDeltaKind::ToolUseInput => "tool_use_input",
        ProviderDeltaKind::ToolUseStop => "tool_use_stop",
        ProviderDeltaKind::Usage => "usage",
        ProviderDeltaKind::Finish => "finish",
    }
}

/// The wire name of a block's visibility.
fn visibility_name(visibility: BlockVisibility) -> &'static str {
    match visibility {
        BlockVisibility::Collapsed => "collapsed",
        BlockVisibility::Public => "public",
        BlockVisibility::Hidden => "hidden",
        BlockVisibility::Debug => "debug",
    }
}

/// Read a usage figure the provider reported under any of its names.
fn usage_int(usage: &IndexMap<String, Value>, keys: &[&str]) -> i64 {
    for key in keys {
        let read = match usage.get(*key) {
            Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0) as i64,
            Some(Value::String(text)) => text.parse().unwrap_or(0),
            _ => 0,
        };
        if read != 0 {
            return read;
        }
    }
    0
}

/// Decide which of the three mechanisms gets this request's forced tool.
///
/// A forced choice may only ever name a tool THIS request advertises: forcing
/// an unadvertised tool refuses the whole request, and a clipped surface can
/// drop a tool any of the three wanted.
///
/// A run-level precondition wins. The three are different concerns — the
/// precondition is a promise to the caller that this tool runs before the
/// agent answers, the convergence hint is an internal nudge toward finishing
/// a file, the read-back gate is a debt the agent took on by delegating — and
/// only the promise has a deadline. While a precondition is outstanding the
/// other two are not even read, so whatever they decided is still pending, and
/// still forced, once the promise is kept.
///
/// Convergence beats read-back for the same reason: its hint forces exactly
/// the next stream, and a stream spent elsewhere is a stream a half-written
/// file spends unfinished, while the pending-read set is durable and loses
/// nothing by waiting a turn.
fn resolve_forced_tool_choice(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    context: &Bound<'_, PyAny>,
    extra: &Bound<'_, PyDict>,
) -> PyResult<Option<Py<PyAny>>> {
    let advertises = |name: &str| -> PyResult<bool> {
        for tool in context.getattr("tools")?.try_iter()? {
            let tool = tool?;
            if let Ok(declared) = tool.getattr("name")
                && declared.extract::<String>().ok().as_deref() == Some(name)
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let preconditions = py.import("protocore.runtime.run_tool_preconditions")?;
    let outstanding = preconditions.call_method1("outstanding_tool", (engine,))?;
    if !outstanding.is_none() {
        let name: String = outstanding.extract()?;
        // Unlike the hint below, an unforceable precondition is charged as a
        // SPENT attempt rather than deferred: the caller was promised this
        // call, so a surface that never offers the tool has to end the run
        // rather than let it answer anyway.
        if advertises(&name)? {
            extra.set_item("forced_tool_choice", &name)?;
            preconditions.call_method1("charge_attempt", (engine,))?;
        } else {
            let kwargs = PyDict::new(py);
            kwargs.set_item(
                "error",
                format!(
                    "{name} was not advertised on this turn's tool surface, so it could not be forced"
                ),
            )?;
            preconditions.call_method("charge_attempt", (engine,), Some(&kwargs))?;
        }
        return Ok(None);
    }
    // The convergence driver's hint is consumed here so it forces exactly the
    // next stream, and degrades to a strong prose nudge — still bounded — on an
    // adapter that ignores the key. PEEK first, and only pop when the surface
    // includes the tool: an unconditional pop drops the hint on a clipped
    // surface, with the continue message and the budget charge already
    // settled, and the model never sees a forced choice at all. A later stream
    // whose surface does include the tool picks the hint back up.
    let longfile = py.import("protocore.runtime.longfile_convergence")?;
    let peeked = longfile.call_method1("peek_force_next_tool", (engine,))?;
    if !peeked.is_none()
        && let Ok(name) = peeked.extract::<String>()
        && advertises(&name)?
    {
        longfile.call_method1("take_force_next_tool", (engine,))?;
        extra.set_item("forced_tool_choice", &name)?;
        return Ok(None);
    }
    // Nothing else wants the slot. A convergence hint that could not be forced
    // this turn has left it empty and kept its own state, so taking it here
    // costs that driver nothing.
    //
    // The read-back gate: while a result's declared files are unread, force
    // the read tool so the agent cannot answer out of the one-line pointer it
    // was handed. Same peek-then-charge discipline as the hint above — the
    // pending set is not touched when the read tool is missing from this
    // turn's surface, and no attempt is charged for a stream the model was
    // never offered it on.
    let pending = py.import("protocore.runtime.pending_reads")?;
    let released = pending.call_method1("release_exhausted", (engine,))?;
    let mut announced: Option<Py<PyAny>> = None;
    if released.is_truthy()? {
        // The bound is spent: the files could not be opened. Say so on the
        // run's stream and hand the surface back, rather than forcing a read
        // that will never land.
        announced = Some(same_state_change(py, engine, "pending_reads_released")?);
    }
    let readback = pending.call_method1("peek_forced_tool", (engine,))?;
    if readback.is_none() {
        return Ok(announced);
    }
    let name: String = readback.extract()?;
    // The wind-down permits exactly one dispatch, the run's terminal tool; a
    // forced read under it surfaces a refusal and burns the turn. The pending
    // set survives, so a run that leaves the latch still owes its reads.
    //
    // Both bail-outs are RECORDED rather than merely taken: an uncharged,
    // unforced turn is otherwise indistinguishable in a log from one where
    // nothing ever declared a read-back.
    let note = |reason: &str| -> PyResult<()> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("reason", reason)?;
        pending.call_method("note_not_forced", (engine,), Some(&kwargs))?;
        Ok(())
    };
    if terminal_only_enforced(py, engine.clone())? {
        note("terminal_only_enforced")?;
    } else if !advertises(&name)? {
        note("tool_not_on_surface")?;
    } else {
        pending.call_method1("charge_forced_attempt", (engine,))?;
        extra.set_item("forced_tool_choice", &name)?;
    }
    Ok(announced)
}

/// Drive one provider stream, and put every delta on the wire as it lands.
///
/// Mutates `result` in place so the caller can branch on the finish reason and
/// the calls once the stream is over. The body is separate from the loop
/// around it so that loop can wrap it in the recovery handlers.
///
/// The prompt-cache breakpoints ride on the request's extras. They come from a
/// pure function, so the same input gives the same hints with no IO, and an
/// adapter that does not recognise the key ignores them.
#[pyfunction]
#[pyo3(name = "_drive_one_stream")]
#[pyo3(signature = (engine, context, result, *, previous_tool_results_ready_at=None))]
fn drive_one_stream(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    context: Bound<'_, PyAny>,
    result: Bound<'_, PyAny>,
    previous_tool_results_ready_at: Option<f64>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let context = context.unbind();
    let result = result.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        drive_stream(
            &driven_shared,
            &held,
            &context,
            &result,
            previous_tool_results_ready_at,
        )
        .await
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

async fn drive_stream(
    driven_shared: &Shared,
    held: &Py<PyAny>,
    context: &Py<PyAny>,
    result: &Py<PyAny>,
    previous_tool_results_ready_at: Option<f64>,
) -> PyResult<()> {
    let prepared = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = held.bind(py);
        let context = context.bind(py);
        let rc = rc_snapshot(engine)?;
        let max_context: f64 = context
            .getattr("budgets")?
            .getattr("max_context")?
            .extract()?;
        let mut max_output_tokens =
            1.max((max_context * rc.llm_output_max_tokens_ratio) as i64);
        // The global per-message output cap. Kept so the final-turn floor below
        // can never exceed it — the reserve claws tokens back DOWN within this
        // cap, it is not a raise of it.
        let output_cap_before_band = max_output_tokens;
        // The band subtracts a calibrated drift margin from the per-call output
        // budget so the prompt plus the cap stay under the provider's window
        // even when the local estimator misjudges how far an escape sequence
        // inflates. With no band wired the helper returns zero and nothing
        // changes.
        let safety_band = resolve_safety_band_value(py, engine.clone())?;
        if safety_band > 0 {
            max_output_tokens = 1.max(max_output_tokens - safety_band);
        }
        // The final-turn reserve floors the post-band budget on the terminal
        // turn so the model can emit its message, its refs and its outcome.
        max_output_tokens = apply_terminal_synthesis_output_reserve(
            py,
            engine.clone(),
            max_output_tokens,
            output_cap_before_band,
        )?;

        let sections: Vec<String> = context.getattr("system_prompt_sections")?.extract()?;
        let messages = messages_from_py(&context.getattr("messages")?)?;
        let mut full_messages = loop_decisions::prepend_system_sections(&sections, &messages);
        // The pairing repair runs on EVERY request, at the wire boundary: it
        // fills a failed result in for an unanswered call, strips a result
        // whose call is gone, and drops a duplicate id — so the wire survives
        // orphaning from any source, not only the ones each producer was fixed
        // for. Before the breakpoints, so those address the final list.
        full_messages = loop_decisions::repair_outbound_tool_pairing(
            &full_messages,
            &rc.tool_result_pairing_repair_placeholder,
        );
        // A system message past the first position is normalised to a user one
        // at the same boundary: a provider refuses the request outright over
        // it, and a compaction summary persisted under the old shape still
        // carries one. The genuine prefix at the front is untouched.
        let (normalized, converted) =
            loop_decisions::normalize_outbound_system_messages(&full_messages);
        full_messages = normalized;
        if converted > 0
            && !engine
                .getattr("_outbound_system_normalized_warned")
                .map(|value| value.is_truthy().unwrap_or(false))
                .unwrap_or(false)
        {
            engine.setattr("_outbound_system_normalized_warned", true)?;
            warn(
                py,
                &format!(
                    "normalized {converted} non-leading system message(s) to user role at the request boundary (vLLM-400 guard; likely a legacy compaction summary from a persisted snapshot)"
                ),
            )?;
        }

        let outbound = PyList::empty(py);
        for message in &full_messages {
            outbound.append(message_to_py(py, message.clone())?)?;
        }
        // Recomputed once per provider call rather than threaded through the
        // engine: the function is cheap and linear in the messages. An adapter
        // that does not recognise the key ignores the hints.
        let breakpoints = py
            .import("protocore.runtime.prompt_caching")?
            .call_method1("apply_system_and_3", (&outbound,))?;
        let extra = PyDict::new(py);
        extra.set_item("cache_breakpoints", &breakpoints)?;
        // The thinking axis rides on every stream so an adapter can translate
        // it. The effort is ALWAYS sent alongside the switch, so the reasoning
        // stays bounded even when thinking is on — the switch alone was
        // measured to truncate the answer. With thinking off the effort is
        // inert. An adapter that does not recognise the keys ignores them.
        extra.set_item(
            "enable_thinking",
            engine.getattr("effective_thinking_enabled")?,
        )?;
        extra.set_item(
            "reasoning_effort",
            engine.getattr("effective_reasoning_effort")?,
        )?;
        let announced = resolve_forced_tool_choice(py, engine, context, &extra)?;

        let observability = PyDict::new(py);
        let config = cfg(engine)?;
        observability.set_item("tenant_id", config.getattr("tenant_id")?)?;
        observability.set_item("run_id", config.getattr("run_id")?)?;
        observability.set_item("parent_run_id", config.getattr("parent_run_id")?)?;
        observability.set_item("session_id", config.getattr("session_id")?)?;
        observability.set_item("agent_id", config.getattr("subagent_id")?)?;
        observability.set_item("call_purpose", "run")?;
        observability.set_item("call_category", provider_call_category(engine.clone())?)?;
        let llm = py.import("protocore.contracts.llm")?;
        let request = PyDict::new(py);
        request.set_item("model", engine.getattr("effective_model_name")?)?;
        request.set_item("messages", &outbound)?;
        request.set_item(
            "tools",
            PyList::new(
                py,
                context
                    .getattr("tools")?
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?,
        )?;
        request.set_item("max_tokens", max_output_tokens)?;
        request.set_item("extra", &extra)?;
        request.set_item(
            "observability",
            llm.getattr("LLMObservabilityContext")?
                .call((), Some(&observability))?,
        )?;
        let request = llm.getattr("LLMRequest")?.call((), Some(&request))?;

        if let Some(ready_at) = previous_tool_results_ready_at {
            let now: f64 = py.import("time")?.call_method0("perf_counter")?.extract()?;
            warn(
                py,
                &format!(
                    "DIAG query.internal_turn_gap run={} tenant={} turn={} gap_ms={:.1} context_messages={} context_tools={} history_messages={}",
                    run_id_of(engine)?,
                    config.getattr("tenant_id")?.str()?,
                    turn_id_of(engine)?,
                    (now - ready_at) * 1000.0,
                    full_messages.len(),
                    context.getattr("tools")?.len()?,
                    history_messages(engine)?.len(),
                ),
            )?;
        }

        let prepared = PyDict::new(py);
        prepared.set_item("surface", tool_surface_advertised_payload(py, engine.clone(), context.clone())?)?;
        prepared.set_item("announced", announced)?;
        prepared.set_item("request", &request)?;
        prepared.set_item(
            "upstream",
            engine
                .getattr("llm")?
                .call_method1("stream_with_tools", (&request,))?,
        )?;
        Ok(prepared.into_any().unbind())
    })?;

    // The read-back release, when it happened, is announced before the surface
    // this request was actually built from.
    let announced =
        Python::attach(|py| -> PyResult<Py<PyAny>> { Ok(prepared.bind(py).get_item("announced")?.unbind()) })?;
    if !Python::attach(|py| announced.bind(py).is_none()) {
        emit(driven_shared, announced).await?;
    }
    let surface = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let prepared = prepared.bind(py);
        event(
            py,
            EventType::ToolSurfaceAdvertised,
            &run_id_of(held.bind(py))?,
            match py_to_value(&prepared.get_item("surface")?)? {
                Value::Object(map) => map,
                _ => Map::new(),
            },
        )
    })?;
    emit(driven_shared, surface).await?;

    let mut block_idx: i64 =
        Python::attach(|py| held.bind(py).call_method0("next_block_idx")?.extract())?;
    // The KIND of the open content block, not a bare flag. Thinking and text
    // deltas must land in separate typed blocks: a reader renders each block by
    // the kind its start declared and silently drops deltas of another type, so
    // a thinking-then-answer stream under one thinking block loses the visible
    // answer live. `None` means no block is open.
    let mut open_block_kind: Option<ProviderDeltaKind> = None;
    // Whether the most recently allocated index belongs to a TOOL block. The
    // wire permits content deltas while a call is still buffered open, so a
    // reopen can land with no open block but the index pointing at the tool
    // block. The reopen path advances the index first, so every emitted block
    // carries an index of its own.
    let mut last_block_was_tool = false;
    // Whether a call that CONTINUES the run has already started inside this
    // message — the whole signal behind the visibility on every block below.
    // Deliberately not the flag above: that one is index bookkeeping and must
    // keep counting the terminal gate call, which allocates an index like any
    // other, whereas this one must not, because that call sits in the same
    // message as the answer. Monotonic within the message — a run that has
    // dispatched a tool cannot un-dispatch it — which is what lets the block's
    // stop settle a value its start had to send conservatively.
    let mut tool_interleaved = false;
    // Decided ONCE, up front: whether this turn's visible text is the redundant
    // post-nudge narration that must not reach the reader or the transcript.
    // The decision is stable for the whole stream, so there is no per-delta
    // cost and no buffering — a suppressed delta is dropped before it opens a
    // block or reaches the text. Thinking and every tool call are untouched.
    let suppress_meta_text =
        Python::attach(|py| suppress_terminal_only_meta_text(held.bind(py).clone()))?;
    // The head of this message's FIRST text block is held off the wire until it
    // is known whether that block opens with process narration. The hold is
    // bounded by the scan ceiling plus the answer floor, and its failure mode
    // is mild: the durable text is appended on every delta as it arrives, so it
    // is complete whatever happens to the buffer, and every path that closes
    // the block flushes it. `None` means not buffering — the split is off, or
    // this block's head is settled, or the prose started in an earlier block.
    let mut head_buffer: Option<String> = None;
    let mut head_scan_available =
        Python::attach(|py| answer_narration_split_active(held.bind(py).clone()))?;

    let iterator = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = held.bind(py);
        let rc = rc_snapshot(engine)?;
        let upstream = prepared.bind(py).get_item("upstream")?;
        let deltas = as_provider_deltas(py, upstream)?;
        let watched = iter_with_idle_watchdog(
            py,
            deltas.bind(py).clone(),
            rc.llm_stream_idle_timeout_seconds,
            rc.llm_stream_stall_threshold_seconds,
            Some(rc.llm_stream_reasoning_idle_timeout_seconds),
        )?;
        Ok(aiter_of(watched.bind(py)))
    })?;

    while let Some(item) = next_item(driven_shared, &iterator).await? {
        if Python::attach(|py| held.bind(py).getattr("stop_requested")?.is_truthy())? {
            break;
        }
        let delta: ProviderDelta =
            Python::attach(|py| read_model(item.bind(py), "ProviderDelta"))?;

        match delta.kind {
            ProviderDeltaKind::Finish => {
                if let Some(open) = open_block_kind {
                    let closing = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
                        let engine = held.bind(py);
                        // Release anything the split is still holding first —
                        // its verdict is final now, and the block cannot close
                        // over text the reader never received.
                        let mut out = pending_head_events(
                            py,
                            engine,
                            result.bind(py),
                            &mut head_buffer,
                            &mut block_idx,
                            tool_interleaved,
                            true,
                        )?;
                        // Every stop carries the SETTLED visibility of the
                        // block it closes, which is the value a reader should
                        // keep. Recomputing rather than echoing what the start
                        // sent is safe in one direction only, and that is the
                        // one needed: the interleaving flag never goes back to
                        // false inside a message, so the settled value can
                        // tighten but can never relax an already-sent collapse.
                        out.push(block_boundary(
                            py,
                            engine,
                            EventType::ContentBlockStop,
                            block_idx,
                            None,
                            open,
                            tool_interleaved,
                            false,
                        )?);
                        Ok(out)
                    })?;
                    for envelope in closing {
                        emit(driven_shared, envelope).await?;
                    }
                    open_block_kind = None;
                }
                Python::attach(|py| {
                    result
                        .bind(py)
                        .setattr("finish_reason", delta.finish_reason.clone())
                })?;
                break;
            }
            ProviderDeltaKind::Usage if delta.usage.is_some() => {
                let usage = delta.usage.clone().unwrap_or_default();
                let cache_read = usage_int(
                    &usage,
                    &[
                        "cache_read_input_tokens",
                        "cache_read_tokens",
                        "cached_tokens",
                    ],
                );
                let cache_creation = usage_int(&usage, &["cache_creation_input_tokens"]);
                let input_tokens = usage_int(&usage, &["input_tokens"]);
                let output_tokens = usage_int(&usage, &["output_tokens"]);
                Python::attach(|py| -> PyResult<()> {
                    let engine = held.bind(py);
                    let kwargs = PyDict::new(py);
                    kwargs.set_item("input_tokens", input_tokens)?;
                    kwargs.set_item("output_tokens", output_tokens)?;
                    kwargs.set_item("cache_read_tokens", cache_read)?;
                    kwargs.set_item("cache_creation_tokens", cache_creation)?;
                    engine
                        .getattr("total_usage")?
                        .call_method("add", (), Some(&kwargs))?;
                    // The same envelope, charged a SECOND time against the
                    // whole tree's cumulative ledger. This engine's own usage
                    // belongs to it and every delegated child gets a fresh one,
                    // so it can never answer "how much has this question cost
                    // in total" — the ledger is shared by reference with every
                    // descendant and does.
                    charge_run_work_tokens(py, engine.clone(), input_tokens, output_tokens)?;
                    // The prompt size the provider itself reported for this
                    // call. Every adapter normalises the FULL prompt, the
                    // cache-read portion included, into this figure, so it
                    // already reflects what the window holds — adding the
                    // cache-read on top would count that subset twice. It
                    // floors the compaction gate against the character
                    // heuristic, which undercounts adversarial content
                    // severalfold.
                    if input_tokens > 0 {
                        engine.setattr("last_observed_prompt_tokens", input_tokens)?;
                    }
                    // The optional observer gets one observation per usage
                    // envelope. The runtime cannot import the host's metrics,
                    // so the host injects the observer; the breakpoints are the
                    // hints assembled above, and an adapter that ignores the
                    // key still surfaces the count.
                    let observer = cfg(engine)?.getattr("cache_observer")?;
                    if !observer.is_none() {
                        let hints = prepared
                            .bind(py)
                            .get_item("request")?
                            .getattr("extra")?
                            .call_method1("get", ("cache_breakpoints", PyList::empty(py)))?;
                        let kwargs = PyDict::new(py);
                        kwargs.set_item("tenant_id", cfg(engine)?.getattr("tenant_id")?)?;
                        kwargs.set_item("cache_read_tokens", cache_read)?;
                        kwargs.set_item("prompt_tokens", input_tokens)?;
                        kwargs.set_item("cache_breakpoint_count", hints.len()?)?;
                        observer.call_method("record_run_cache_hit_rate", (), Some(&kwargs))?;
                    }
                    Ok(())
                })?;
                continue;
            }
            ProviderDeltaKind::Text | ProviderDeltaKind::Thinking => {
                // The redundant post-nudge text is dropped entirely: nothing on
                // the wire and nothing appended, so it reaches neither the
                // transcript nor a preview. Text only; thinking still flows. An
                // open block is left as it is and closed by the next transition,
                // so the index bookkeeping stays valid, and this turn's own tool
                // calls are unaffected.
                if suppress_meta_text && delta.kind == ProviderDeltaKind::Text {
                    continue;
                }
                if let Some(open) = open_block_kind
                    && open != delta.kind
                {
                    // A kind transition closes the open block and starts a
                    // fresh one, so every block stays single-kind end to end,
                    // mirroring the per-kind buffers the transcript keeps.
                    let closing = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
                        let engine = held.bind(py);
                        let mut out = pending_head_events(
                            py,
                            engine,
                            result.bind(py),
                            &mut head_buffer,
                            &mut block_idx,
                            tool_interleaved,
                            true,
                        )?;
                        out.push(block_boundary(
                            py,
                            engine,
                            EventType::ContentBlockStop,
                            block_idx,
                            None,
                            open,
                            tool_interleaved,
                            false,
                        )?);
                        Ok(out)
                    })?;
                    for envelope in closing {
                        emit(driven_shared, envelope).await?;
                    }
                    open_block_kind = None;
                    block_idx = Python::attach(|py| {
                        held.bind(py).call_method0("next_block_idx")?.extract()
                    })?;
                }
                if open_block_kind.is_none() {
                    let opening = Python::attach(|py| -> PyResult<Py<PyAny>> {
                        let engine = held.bind(py);
                        // When the most recently allocated block was a tool's,
                        // the current index belongs to it. Allocate a fresh one
                        // so this block's start does not collide with the tool
                        // block on the wire.
                        if last_block_was_tool {
                            block_idx = engine.call_method0("next_block_idx")?.extract()?;
                        }
                        // Say where this block belongs the moment it opens, so a
                        // live reader can place it without waiting for the run
                        // to end and without inspecting its text. Public unless
                        // the model has already committed to a call in this same
                        // message; nothing stronger is knowable yet, which is
                        // why the matching stop re-states it.
                        block_boundary(
                            py,
                            engine,
                            EventType::ContentBlockStart,
                            block_idx,
                            Some(delta.kind),
                            delta.kind,
                            tool_interleaved,
                            false,
                        )
                    })?;
                    emit(driven_shared, opening).await?;
                    open_block_kind = Some(delta.kind);
                    // Arm the narration buffer on the block that STARTS this
                    // message's prose, and only that one: the cut is recorded as
                    // an offset into the message's text, which is this block's
                    // offset exactly while that text is still empty, and a later
                    // text block in the same message shares a row with the call
                    // between them and is already collapsed.
                    if head_scan_available && delta.kind == ProviderDeltaKind::Text {
                        head_buffer = Some(String::new());
                        head_scan_available = false;
                    }
                }
                if delta.kind == ProviderDeltaKind::Text {
                    // Accumulated BEFORE anything is emitted, so the durable
                    // text is whole no matter what the wire-side buffer does
                    // with it.
                    let content = delta.content.clone().unwrap_or_default();
                    Python::attach(|py| -> PyResult<()> {
                        result.bind(py).call_method1("append_text", (&content,))?;
                        Ok(())
                    })?;
                    if let Some(buffered) = head_buffer.as_mut() {
                        buffered.push_str(&content);
                        let released = Python::attach(|py| {
                            pending_head_events(
                                py,
                                held.bind(py),
                                result.bind(py),
                                &mut head_buffer,
                                &mut block_idx,
                                tool_interleaved,
                                false,
                            )
                        })?;
                        for envelope in released {
                            emit(driven_shared, envelope).await?;
                        }
                        continue;
                    }
                } else {
                    // A turn that emits only thinking, with no text and no
                    // calls, is the trap the recovery branch answers by
                    // injecting a continue and re-streaming.
                    let content = delta.content.clone().unwrap_or_default();
                    Python::attach(|py| -> PyResult<()> {
                        result.bind(py).call_method1("append_reasoning", (&content,))?;
                        Ok(())
                    })?;
                }
                for envelope in translate_delta(held, &delta, block_idx)? {
                    emit(driven_shared, envelope).await?;
                }
                continue;
            }
            ProviderDeltaKind::ToolUseStart => {
                // The flag flips BEFORE the open block closes. This is the
                // moment the ambiguity the stream started with resolves: text
                // that had to open public because nothing yet proved otherwise
                // is now proven to be narration, and its stop is the first
                // frame able to say so. Doing this after the stop would publish
                // the stale value and leave the live view disagreeing with the
                // transcript for the rest of the run.
                if !tool_interleaved {
                    tool_interleaved = Python::attach(|py| {
                        tool_call_continues_run(held.bind(py).clone(), delta.tool_name.clone())
                    })?;
                }
                if let Some(open) = open_block_kind {
                    let closing = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
                        let engine = held.bind(py);
                        let mut out = pending_head_events(
                            py,
                            engine,
                            result.bind(py),
                            &mut head_buffer,
                            &mut block_idx,
                            tool_interleaved,
                            true,
                        )?;
                        out.push(block_boundary(
                            py,
                            engine,
                            EventType::ContentBlockStop,
                            block_idx,
                            None,
                            open,
                            tool_interleaved,
                            false,
                        )?);
                        Ok(out)
                    })?;
                    for envelope in closing {
                        emit(driven_shared, envelope).await?;
                    }
                    open_block_kind = None;
                }
                block_idx = Python::attach(|py| -> PyResult<i64> {
                    let engine = held.bind(py);
                    let idx: i64 = engine.call_method0("next_block_idx")?.extract()?;
                    if let (Some(call_id), Some(name)) = (&delta.tool_call_id, &delta.tool_name) {
                        engine.call_method1("remember_tool_name", (call_id, name))?;
                    }
                    Ok(idx)
                })?;
                // Mark the freshly allocated block as a tool's, so a later
                // reopen advances to a fresh index instead of reusing this one.
                last_block_was_tool = true;
                for envelope in translate_delta(held, &delta, block_idx)? {
                    emit(driven_shared, envelope).await?;
                }
                continue;
            }
            ProviderDeltaKind::ToolUseInput => {
                for envelope in translate_delta(held, &delta, block_idx)? {
                    emit(driven_shared, envelope).await?;
                }
                continue;
            }
            ProviderDeltaKind::ToolUseStop => {
                for envelope in translate_delta(held, &delta, block_idx)? {
                    emit(driven_shared, envelope).await?;
                }
                if let Some(call_id) = &delta.tool_call_id {
                    // The parser's truncation signal rides onto the call, so
                    // the recovery branch can tell "the model emitted a whole
                    // call then stopped" from "the model ran out of output
                    // tokens mid-arguments". The second flag surfaces every
                    // wire-level truncation signature whatever the finish
                    // reason, which is what the detection keys on when a stop
                    // arrives mid-call.
                    Python::attach(|py| -> PyResult<()> {
                        let engine = held.bind(py);
                        let kwargs = PyDict::new(py);
                        kwargs.set_item("id", call_id)?;
                        kwargs.set_item(
                            "name",
                            engine.call_method1("tool_name_for", (call_id,))?,
                        )?;
                        kwargs.set_item(
                            "arguments",
                            match &delta.tool_input_final {
                                Some(arguments) => pythonize::pythonize(
                                    py,
                                    &Value::Object(arguments.clone().into_iter().collect()),
                                )?
                                .unbind(),
                                None => PyDict::new(py).into_any().unbind(),
                            },
                        )?;
                        kwargs.set_item(
                            "truncated_by_output_cap",
                            delta.truncated_by_output_cap,
                        )?;
                        kwargs
                            .set_item("args_partial_truncated", delta.args_partial_truncated)?;
                        let call = py
                            .import("protocore.contracts.types")?
                            .getattr("ToolCall")?
                            .call((), Some(&kwargs))?;
                        result
                            .bind(py)
                            .getattr("tool_calls")?
                            .call_method1("append", (call,))?;
                        Ok(())
                    })?;
                }
                // Clear the tool-block flag and allocate a fresh index for any
                // block that follows. The common "tool then finish" path pays
                // nothing on the wire, but a text delta after the stop would
                // otherwise reopen on the tool's index.
                last_block_was_tool = false;
                block_idx =
                    Python::attach(|py| held.bind(py).call_method0("next_block_idx")?.extract())?;
                continue;
            }
            _ => continue,
        }
    }

    // A still-open block is closed on EVERY exit that is not a finish delta.
    // That branch closes its block inline before breaking; the two others do
    // not — the stop-requested break at the top of the loop, and a clean
    // exhaustion with no finish delta at all, which is the shape a truncated
    // stream tail leaves behind. Without this the open start has no matching
    // stop and a reader is left with a block that never ends. Idempotent: a
    // no-op when the finish branch already closed it.
    if let Some(open) = open_block_kind {
        let closing = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
            let engine = held.bind(py);
            let mut out = pending_head_events(
                py,
                engine,
                result.bind(py),
                &mut head_buffer,
                &mut block_idx,
                tool_interleaved,
                true,
            )?;
            out.push(block_boundary(
                py,
                engine,
                EventType::ContentBlockStop,
                block_idx,
                None,
                open,
                tool_interleaved,
                false,
            )?);
            Ok(out)
        })?;
        for envelope in closing {
            emit(driven_shared, envelope).await?;
        }
    }
    Ok(())
}

/// The envelopes one delta becomes on the wire, if any.
fn translate_delta(
    engine: &Py<PyAny>,
    delta: &ProviderDelta,
    block_idx: i64,
) -> PyResult<Vec<Py<PyAny>>> {
    Python::attach(|py| {
        let engine = engine.bind(py);
        let run_id = run_id_of(engine)?;
        let turn_id = turn_id_of(engine)?;
        delta_bridge::delta_to_turn_events(delta, &run_id, &turn_id, block_idx)
            .into_iter()
            .map(|envelope| turn_event_to_py(py, envelope))
            .collect()
    })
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
    m.add_function(wrap_pyfunction!(enter_soft_stop, &m)?)?;
    m.add_function(wrap_pyfunction!(soft_stop_turn_budget, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_call_budget_reached, &m)?)?;
    m.add_function(wrap_pyfunction!(emit_state_change, &m)?)?;
    m.add_function(wrap_pyfunction!(maybe_run_settled_event, &m)?)?;
    m.add_function(wrap_pyfunction!(tokens_used_payload, &m)?)?;
    m.add_function(wrap_pyfunction!(observability_context, &m)?)?;
    m.add_function(wrap_pyfunction!(provider_call_category, &m)?)?;
    m.add_function(wrap_pyfunction!(pin_keep_flag, &m)?)?;
    m.add_function(wrap_pyfunction!(resolved_terminal_tool_name, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_only_enforced, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_only_blocks, &m)?)?;
    m.add_function(wrap_pyfunction!(history_has_terminal_tool_result, &m)?)?;
    m.add_function(wrap_pyfunction!(history_tool_result_is_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_tool_nudge_required, &m)?)?;
    m.add_function(wrap_pyfunction!(dispatch_outcome_is_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(history_has_file_write_result, &m)?)?;
    m.add_function(wrap_pyfunction!(run_did_non_terminal_work, &m)?)?;
    m.add_function(wrap_pyfunction!(prose_gate_just_injected, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_deadline_reached, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_max_consecutive_tool_errors, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_safety_band_value, &m)?)?;
    m.add_function(wrap_pyfunction!(llm_history, &m)?)?;
    m.add_function(wrap_pyfunction!(text_delta_events, &m)?)?;
    m.add_function(wrap_pyfunction!(apply_stream_loop_guard, &m)?)?;
    m.add_function(wrap_pyfunction!(block_identical_tools, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_surface_advertised_payload, &m)?)?;
    m.add_function(wrap_pyfunction!(rule_project_roots, &m)?)?;
    m.add_function(wrap_pyfunction!(rule_file_tuples, &m)?)?;
    m.add_function(wrap_pyfunction!(activate_rules_from_tool, &m)?)?;
    m.add_function(wrap_pyfunction!(inject_queue_into_history, &m)?)?;
    m.add_function(wrap_pyfunction!(inject_steer_into_history, &m)?)?;
    m.add_function(wrap_pyfunction!(inject_follow_up_into_history, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_content_schema, &m)?)?;
    m.add_function(wrap_pyfunction!(is_content_mutation_truncation, &m)?)?;
    m.add_function(wrap_pyfunction!(is_parallel_safe_tool, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_is_delegation, &m)?)?;
    m.add_function(wrap_pyfunction!(is_delegation_parallel_safe, &m)?)?;
    m.add_function(wrap_pyfunction!(ensure_tool_dispatcher, &m)?)?;
    m.add_function(wrap_pyfunction!(reload_live_control, &m)?)?;
    m.add_function(wrap_pyfunction!(persist_live_control, &m)?)?;
    m.add_function(wrap_pyfunction!(populate_discovered_rules, &m)?)?;
    m.add_function(wrap_pyfunction!(safe_hook_invoke, &m)?)?;
    m.add_function(wrap_pyfunction!(maybe_place_background_wakes, &m)?)?;
    m.add_function(wrap_pyfunction!(emit_voluntary_completion, &m)?)?;
    m.add_function(wrap_pyfunction!(emit_dispatch_cancel_teardown, &m)?)?;
    m.add_function(wrap_pyfunction!(classified_failure_reason, &m)?)?;
    m.add_function(wrap_pyfunction!(reason_permits_provider_advance, &m)?)?;
    m.add_function(wrap_pyfunction!(advance_provider_chain, &m)?)?;
    m.add_function(wrap_pyfunction!(as_provider_deltas, &m)?)?;
    m.add_function(wrap_pyfunction!(iter_with_idle_watchdog, &m)?)?;
    m.add_function(wrap_pyfunction!(ensure_run_skill_catalog, &m)?)?;
    m.add_function(wrap_pyfunction!(merge_pinned_skills, &m)?)?;
    m.add_function(wrap_pyfunction!(load_triggered_skill_bodies, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_skill_bundle, &m)?)?;
    m.add_function(wrap_pyfunction!(run_compaction, &m)?)?;
    m.add_function(wrap_pyfunction!(rebuild_context_for_recovery, &m)?)?;
    m.add_function(wrap_pyfunction!(run_written_content_by_path, &m)?)?;
    m.add_function(wrap_pyfunction!(pointer_answer_evidence, &m)?)?;
    m.add_function(wrap_pyfunction!(pointer_answer_repair_budget_spent, &m)?)?;
    m.add_function(wrap_pyfunction!(charge_pointer_answer_repair, &m)?)?;
    m.add_function(wrap_pyfunction!(release_pointer_answer_repair, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_tool_carries_answer_field, &m)?)?;
    m.add_function(wrap_pyfunction!(suppress_terminal_only_meta_text, &m)?)?;
    m.add_function(wrap_pyfunction!(apply_terminal_synthesis_output_reserve, &m)?)?;
    m.add_function(wrap_pyfunction!(resolved_terminal_tool_nudge_text, &m)?)?;
    m.add_function(wrap_pyfunction!(append_terminal_tool_nudge, &m)?)?;
    m.add_function(wrap_pyfunction!(append_answer_floor_repair_turn, &m)?)?;
    m.add_function(wrap_pyfunction!(finalize_prose_gate_applies, &m)?)?;
    m.add_function(wrap_pyfunction!(plain_stop_answer_floor_applies, &m)?)?;
    m.add_function(wrap_pyfunction!(preserve_completed_answer_on_stream_error, &m)?)?;
    m.add_function(wrap_pyfunction!(complete_run_on_preserved_answer, &m)?)?;
    m.add_function(wrap_pyfunction!(append_empty_completion_redrive_nudge, &m)?)?;
    m.add_function(wrap_pyfunction!(emit_empty_completion_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(emit_tool_precondition_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(observed_ref_ledger_refs, &m)?)?;
    m.add_function(wrap_pyfunction!(observed_ref_ledger_size, &m)?)?;
    m.add_function(wrap_pyfunction!(run_has_final_answer, &m)?)?;
    m.add_function(wrap_pyfunction!(this_run_messages, &m)?)?;
    m.add_function(wrap_pyfunction!(this_run_model_turns, &m)?)?;
    m.add_function(wrap_pyfunction!(has_visible_assistant_prose_after_work, &m)?)?;
    m.add_function(wrap_pyfunction!(visible_answer_after_work, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_name_for_call_id, &m)?)?;
    m.add_function(wrap_pyfunction!(history_has_tool_result, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_only_error_message, &m)?)?;
    m.add_function(wrap_pyfunction!(answer_narration_split_active, &m)?)?;
    m.add_function(wrap_pyfunction!(settled_narration_split, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_call_continues_run, &m)?)?;
    m.add_function(wrap_pyfunction!(transient_retry_backoff_seconds, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_result_content_with_finalization_hint, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_candidate_snapshot_args, &m)?)?;
    m.add_function(wrap_pyfunction!(merge_run_metadata_into, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_subagent_tree_budget, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_run_work_ledger, &m)?)?;
    m.add_function(wrap_pyfunction!(charge_run_work_tokens, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_subagent_tree_permit, &m)?)?;
    m.add_function(wrap_pyfunction!(run_work_delegation_refusal, &m)?)?;
    m.add_function(wrap_pyfunction!(run_work_refusal_dispatch, &m)?)?;
    m.add_function(wrap_pyfunction!(synthesize_delegation_error_result, &m)?)?;
    m.add_function(wrap_pyfunction!(deep_copy_helper_value_py, &m)?)?;
    m.add_function(wrap_pyfunction!(snapshot_dispatcher_helper_state, &m)?)?;
    m.add_function(wrap_pyfunction!(restore_dispatcher_helper_state, &m)?)?;
    m.add_function(wrap_pyfunction!(rehydrate_satisfied_from_history, &m)?)?;
    m.add_function(wrap_pyfunction!(build_replay_metadata, &m)?)?;
    m.add_function(wrap_pyfunction!(record_chunk_write_success, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_terminal_candidate_corrective, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_candidate_repair_applies, &m)?)?;
    m.add_function(wrap_pyfunction!(pre_dispatch_terminal_verify_applies, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_pre_dispatch_terminal_veto, &m)?)?;
    m.add_function(wrap_pyfunction!(circuit_breaker_track_and_maybe_trip, &m)?)?;
    m.add_function(wrap_pyfunction!(ingest_tool_evidence, &m)?)?;
    m.add_function(wrap_pyfunction!(apply_deferred_tool_history, &m)?)?;
    m.add_function(wrap_pyfunction!(rewrite_deferred_tool_result_events, &m)?)?;
    m.add_function(wrap_pyfunction!(persist_partial_attempt_to_history, &m)?)?;
    m.add_function(wrap_pyfunction!(build_truncation_chunk_recovery_text, &m)?)?;
    m.add_function(wrap_pyfunction!(assert_history_has_matching_pending_tool_use, &m)?)?;
    m.add_function(wrap_pyfunction!(emit_llm_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(handle_context_window_exceeded, &m)?)?;
    m.add_function(wrap_pyfunction!(pre_tool_use_match_predicate, &m)?)?;
    m.add_function(wrap_pyfunction!(dispatch_subagent_under_semaphore, &m)?)?;
    m.add_function(wrap_pyfunction!(maybe_inject_pre_terminal_self_verify, &m)?)?;
    m.add_function(wrap_pyfunction!(drain_dispatch_tool_deferred, &m)?)?;
    m.add_function(wrap_pyfunction!(dispatch_tool, &m)?)?;
    m.add_function(wrap_pyfunction!(salvage_truncated_write_to_disk, &m)?)?;
    m.add_function(wrap_pyfunction!(maybe_seal_longfile_at_voluntary_finish, &m)?)?;
    m.add_function(wrap_pyfunction!(maybe_drive_longfile_convergence, &m)?)?;
    m.add_function(wrap_pyfunction!(resume_approved_tool, &m)?)?;
    m.add_function(wrap_pyfunction!(replay_dispatcher_helper_state, &m)?)?;
    m.add_class::<StreamAttemptResult>()?;
    m.add_function(wrap_pyfunction!(drive_one_stream, &m)?)?;
    m.add_class::<HookMatchPredicate>()?;
    m.add_class::<AdmitEvidence>()?;
    m.add("HelperStateTooDeep", m.py().get_type::<HelperStateTooDeep>())?;
    m.add(
        "_DISPATCHER_HELPER_KEYS_TO_SNAPSHOT",
        PyTuple::new(m.py(), DISPATCHER_HELPER_KEYS_TO_SNAPSHOT)?,
    )?;
    m.add("_OBSERVED_REF_LEDGER_HELPER_KEY", loop_decisions::OBSERVED_REF_LEDGER_HELPER_KEY)?;
    m.add("_CONTENT_READ_LEDGER_HELPER_KEY", loop_decisions::CONTENT_READ_LEDGER_HELPER_KEY)?;
    m.add("_HEARTBEAT_OBSERVED_UNAVAILABLE", loop_decisions::HEARTBEAT_OBSERVED_UNAVAILABLE)?;
    m.add("_TERMINAL_TOOL_ANSWER_ARG_NAMES", PyTuple::new(m.py(), TERMINAL_TOOL_ANSWER_ARG_NAMES)?)?;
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
