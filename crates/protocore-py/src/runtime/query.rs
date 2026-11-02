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
use protocore::contracts::skills::SkillIndexEntry;
use protocore::contracts::tool_chunking::CHUNKABLE_CONTENT_MUTATION_ALLOWLIST;
use protocore::contracts::tools::{
    SUBAGENT_DISPATCH_GROUP_METADATA_KEY, SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    SUBAGENT_TREE_PERMIT_METADATA_KEY,
};
use protocore::contracts::types::utc_now;
use protocore::contracts::types::{
    BlockVisibility, ContentBlock, Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    SYNTHETIC_RECOVERY_CIRCUIT_BREAKER, SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL,
    SYNTHETIC_RECOVERY_LONGFILE_CONTINUE, SYNTHETIC_RECOVERY_LONGFILE_SALVAGE,
    SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL, SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE,
    SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE,
    SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY, SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY,
    SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR, SYNTHETIC_RECOVERY_TERMINAL_REPAIR,
    SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE, SYNTHETIC_RECOVERY_THINKING_CONTINUE,
    SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE, TERMINAL_TOOL_METADATA_KEY,
    TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY,
};
use protocore::runtime::context::{budgets, manager};
use protocore::runtime::events::{EventType, TurnEvent};
use protocore::runtime::llm::delta_bridge;
use protocore::runtime::query as loop_decisions;
use protocore::runtime::query::INTERNAL_ERROR_KIND;
use protocore::runtime::query::TERMINAL_TOOL_ANSWER_ARG_NAMES;
use protocore::runtime::soft_stop::{
    CAUSE_DEADLINE, CAUSE_MAX_TURNS, CAUSE_OUTPUT_TOKEN_BUDGET, CAUSE_PROVIDER_ERROR,
    CAUSE_TOOL_CALL_BUDGET,
};
use protocore::runtime::tool_dispatch::{
    DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY, DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY,
    DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY, DISPATCH_STRUCTURED_ERROR_METADATA_KEY,
    HELPER_SUBAGENT_TREE_BUDGET_KEY, HELPER_SUBAGENT_TREE_PERMIT_KEY,
    STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY, STRUCTURED_ERROR_REASON_KEY,
};
use protocore::runtime::{
    compact_checkpoint, loop_guard, result_eviction, skill_index, tool_result_split,
};

use crate::compat::{
    facade_member, json_to_py, py_to_value, read_model, register_submodule, wrap_model,
};
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::types::{message_from_py, message_to_py};
use crate::coroutine::{
    NativeAsyncGenerator, NativeCoroutine, Settled, Shared, await_py, emit, shared,
};
use crate::runtime::compact_checkpoint::PyCompactCheckpoint;
use crate::runtime::context::compaction::messages_from_py;
use crate::runtime::events::envelope::turn_event_to_py;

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

/// Say something, and keep the failure that occasioned it.
///
/// A record of a crash that names no line of code answers nothing: the
/// incident this exists for left a recursion failure in the run's row and one
/// traceback-less line, and which of several recursive walks had blown the
/// stack could not be recovered from anything that was kept.
fn warn_with(py: Python<'_>, message: &str, exc: &Bound<'_, PyAny>) -> PyResult<()> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("exc_info", exc)?;
    py.import("protocore.logging_utils")?
        .call_method1("get_logger", (LOGGER_NAME,))?
        .call_method("warning", (message,), Some(&kwargs))?;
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
    Ok(loop_decisions::safe_finalization_reason_suffix(Some(
        &value,
    )))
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
    Ok(
        PyList::new(py, loop_decisions::truncated_call_paths(&batch))?
            .into_any()
            .unbind(),
    )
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
    let (rebuilt, inserted) = loop_decisions::synthesize_missing_tool_results(&read, error_content);
    if inserted == 0 {
        return Ok(0);
    }
    // The reference rewrites the caller's own list in place, so a holder of it
    // sees the pairing it now has.
    let replacement = PyList::empty(py);
    for message in rebuilt {
        replacement.append(message_to_py(py, message)?)?;
    }
    history.set_item(pyo3::types::PySlice::new(py, 0, isize::MAX, 1), replacement)?;
    Ok(inserted)
}

/// Every skill name a text triggers, in the order it names them.
#[pyfunction]
#[pyo3(name = "_triggered_command_names")]
fn triggered_command_names_py(py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
    Ok(
        PyList::new(py, loop_decisions::triggered_command_names(text))?
            .into_any()
            .unbind(),
    )
}

/// Whether THIS run has already produced a substantive visible answer.
#[pyfunction]
#[pyo3(name = "_run_has_final_answer_from")]
fn run_has_final_answer_py(history: Bound<'_, PyAny>) -> PyResult<bool> {
    let read = messages_from_py(&history)?;
    Ok(loop_decisions::run_has_final_answer(
        read.iter()
            .filter(|m| loop_decisions::is_this_run_model_turn(m)),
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
    Ok(loop_decisions::visible_answer_after_work(
        &read,
        terminal_tool,
    ))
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

/// How many compiled `$regex` patterns are kept before the cache starts over.
const HOOK_PATTERN_CACHE_LIMIT: usize = 512;

/// The compiled hook patterns: pattern text -> compiled `re.Pattern`, or
/// `None` for a pattern `re` refuses. A Python dict, so it is read and written
/// under the GIL with no lock of its own.
static HOOK_PATTERN_CACHE: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();

/// A hook's `$regex` answered by Python's own `re`, exactly as the reference
/// answers it: `re.compile(f"^(?:{pattern})$").match(name)`, a pattern that
/// raises `re.error` matching nothing, and anything else `re` raises
/// (`RecursionError`, `OverflowError`, ...) raised to the caller.
pub(crate) struct PythonRePatterns<'py> {
    py: Python<'py>,
}

impl<'py> PythonRePatterns<'py> {
    pub(crate) fn new(py: Python<'py>) -> Self {
        Self { py }
    }

    /// The compiled pattern, once per pattern; `None` when `re` refuses it.
    fn compiled(&self, pattern: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
        let py = self.py;
        let cache = HOOK_PATTERN_CACHE
            .get_or_init(py, || PyDict::new(py).unbind())
            .bind(py);
        if let Some(found) = cache.get_item(pattern)? {
            return Ok((!found.is_none()).then_some(found));
        }
        let re = py.import("re")?;
        let compiled = match re.call_method1("compile", (format!("^(?:{pattern})$"),)) {
            Ok(compiled) => Some(compiled),
            Err(err) if err.is_instance(py, &re.getattr("error")?) => None,
            Err(err) => return Err(err),
        };
        if cache.len() >= HOOK_PATTERN_CACHE_LIMIT {
            cache.clear();
        }
        cache.set_item(
            pattern,
            compiled
                .as_ref()
                .map_or_else(|| py.None().into_bound(py), Clone::clone),
        )?;
        Ok(compiled)
    }
}

impl loop_decisions::ToolNamePatterns for PythonRePatterns<'_> {
    type Error = PyErr;

    fn tool_name_matches(&self, pattern: &str, name: &str) -> PyResult<bool> {
        match self.compiled(pattern)? {
            Some(compiled) => Ok(!compiled.call_method1("match", (name,))?.is_none()),
            None => Ok(false),
        }
    }
}

/// Whether these matchers could match a payload naming this tool.
#[pyfunction]
#[pyo3(name = "_hook_matchers_could_match_tool")]
fn hook_matchers_could_match_tool_py(
    py: Python<'_>,
    matchers: Bound<'_, PyAny>,
    tool_name: &str,
) -> PyResult<bool> {
    let read: IndexMap<String, Value> = match py_to_value(&matchers)? {
        Value::Object(map) => map.into_iter().collect(),
        _ => IndexMap::new(),
    };
    loop_decisions::hook_matchers_could_match_tool_with(
        &read,
        tool_name,
        &PythonRePatterns::new(py),
    )
}

// ---------------------------------------------------------------------------
// reading the engine
// ---------------------------------------------------------------------------
//
// Everything below reads the engine through its attributes rather than off the
// native class, so a focused fixture standing in for one works the way the
// reference lets it.

pub(crate) fn cfg<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    engine.getattr("config")
}

pub(crate) fn rc_of<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    cfg(engine)?.getattr("rc")
}

pub(crate) fn rc_snapshot(engine: &Bound<'_, PyAny>) -> PyResult<RuntimeConstants> {
    snapshot_from_py(&rc_of(engine)?)
}

pub(crate) fn run_id_of(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    cfg(engine)?.getattr("run_id")?.extract()
}

pub(crate) fn turn_id_of(engine: &Bound<'_, PyAny>) -> PyResult<String> {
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
pub(crate) fn event(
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
    if soft_stop
        .call_method1("is_armed", (&engine,))?
        .is_truthy()?
    {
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
fn soft_stop_turn_budget(engine: Bound<'_, PyAny>, assistant_message_idx: i64) -> PyResult<i128> {
    // In i128: the turn cap has no upper bound, and the reference adds ints.
    Ok(i128::from(assistant_message_idx) + i128::from(rc_snapshot(&engine)?.soft_stop_max_turns))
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
fn history_tool_result_is_terminal(engine: Bound<'_, PyAny>, tool_call_id: &str) -> PyResult<bool> {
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
    Ok(expected_terminal_tool(&engine)?.is_some()
        && rc_snapshot(&engine)?.terminal_tool_nudge_enabled)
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
    for message in history
        .iter()
        .filter(|m| loop_decisions::is_this_run_message(m))
    {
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
    let now: f64 = py.import("time")?.call_method0("monotonic")?.extract()?;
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
    let nudge: i64 = engine
        .getattr("_loop_guard_nudge_count")?
        .extract::<i64>()?
        + 1;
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
    out.set_item(
        "retrieval_top_k",
        rc_snapshot(&engine)?.tool_retrieval_top_k,
    )?;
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
    engine
        .getattr("history")?
        .call_method1("append", (&message,))?;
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
pub(crate) async fn next_item(
    shared: &Shared,
    iterator: &Py<PyAny>,
) -> PyResult<Option<Py<PyAny>>> {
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
pub(crate) fn aiter_of(source: &Bound<'_, PyAny>) -> Py<PyAny> {
    match source.call_method0("__aiter__") {
        Ok(iterator) => iterator.unbind(),
        Err(_) => source.clone().unbind(),
    }
}

/// Pull the run's live controls in from wherever the host keeps them.
#[pyfunction]
#[pyo3(name = "_reload_live_control")]
fn reload_live_control(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let reloader = engine
        .getattr("reload_live_control")
        .ok()
        .filter(|r| !r.is_none());
    let Some(reloader) = reloader else {
        return Ok(Settled::value(py, py.None())?.into_any());
    };
    let held = engine.clone().unbind();
    let reloader = reloader.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let awaitable =
            Python::attach(|py| reloader.bind(py).call1((held.bind(py),)).map(Bound::unbind))?;
        await_py(&driven_shared, awaitable).await?;
        Python::attach(|py| Ok(py.None()))
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Write the run's live controls back to wherever the host keeps them.
#[pyfunction]
#[pyo3(name = "_persist_live_control")]
fn persist_live_control(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let persister = engine
        .getattr("persist_live_control")
        .ok()
        .filter(|p| !p.is_none());
    let Some(persister) = persister else {
        return Ok(Settled::value(py, py.None())?.into_any());
    };
    let held = engine.clone().unbind();
    let persister = persister.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let awaitable = Python::attach(|py| {
            persister
                .bind(py)
                .call1((held.bind(py),))
                .map(Bound::unbind)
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
    let done =
        |py: Python<'_>| -> PyResult<Py<PyAny>> { Ok(Settled::value(py, py.None())?.into_any()) };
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
                .call_method1(
                    "invoke",
                    (event.bind(py), payload.bind(py), tenant_id.bind(py)),
                )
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
                let allow =
                    facade_member(py, "protocore.contracts.hooks", "HookActionKind", "ALLOW")?;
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
    let pool = engine
        .getattr("background_pool")
        .ok()
        .filter(|p| !p.is_none());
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
            let rebuilt = py.import("dataclasses")?.call_method(
                "replace",
                (engine.getattr("config")?,),
                Some(&kwargs),
            )?;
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
pub(crate) fn as_provider_deltas(
    py: Python<'_>,
    upstream: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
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
            if first
                .bind(py)
                .is_instance(&llm.getattr("LLMStreamEvent")?)?
            {
                return Ok(1);
            }
            Ok(2)
        })?;
        match shape {
            0 => {
                emit(&driven_shared, first).await?;
                while let Some(item) = next_item(&driven_shared, &iterator).await? {
                    let is_delta = Python::attach(|py| {
                        item.bind(py).is_instance(
                            &py.import("protocore.contracts.llm")?
                                .getattr("ProviderDelta")?,
                        )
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
pub(crate) fn iter_with_idle_watchdog(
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
                        let hint = if in_reasoning_window {
                            "reasoning"
                        } else {
                            "baseline"
                        };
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
                        let window = if in_reasoning_window {
                            "reasoning"
                        } else {
                            "baseline"
                        };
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
                    warn(
                        py,
                        &format!("DIAG skill_catalog.list_failed run_id={run_id}"),
                    )?;
                    Ok(PyList::empty(py).into_any().unbind())
                })?,
            },
            Err(_) => Python::attach(|py| -> PyResult<Py<PyAny>> {
                warn(
                    py,
                    &format!("DIAG skill_catalog.list_failed run_id={run_id}"),
                )?;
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
    let (pinned_names, missing, account_id, run_id) = Python::attach(
        |py| -> PyResult<(Vec<String>, Vec<String>, Py<PyAny>, String)> {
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
        },
    )?;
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
            .call_method1("load", (account_id.bind(py), first.bind(py).getattr("id")?))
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
    let surface =
        engine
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
    let attempts: i64 = engine
        .getattr("_pointer_answer_repair_attempts")?
        .extract()?;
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
    let attempts: i64 = engine
        .getattr("_pointer_answer_repair_attempts")?
        .extract()?;
    if attempts == 0 {
        return Ok(());
    }
    if engine
        .getattr("_pointer_answer_repair_released")?
        .is_truthy()?
    {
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
        history
            .iter()
            .filter(|m| loop_decisions::is_this_run_model_turn(m)),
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
            let change =
                emit_state_change(py, engine.clone(), from_state.clone(), from_state, &reason)?;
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
            let change = emit_state_change(
                py,
                engine.clone(),
                from_state,
                failed.bind(py).clone(),
                reason,
            )?;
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
fn emit_tool_precondition_terminal(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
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
    Ok(PyList::new(
        py,
        loop_decisions::observed_ref_refs(&content_read, &path_observed),
    )?
    .into_any()
    .unbind())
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
fn tool_name_for_call_id(engine: Bound<'_, PyAny>, tool_call_id: &str) -> PyResult<Option<String>> {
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
fn tool_call_continues_run(engine: Bound<'_, PyAny>, tool_name: Option<String>) -> PyResult<bool> {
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
fn merge_run_metadata_into(metadata: Bound<'_, PyDict>, helpers: Bound<'_, PyAny>) -> PyResult<()> {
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
        dispatch
            .getattr("DispatchErrorKind")?
            .getattr("execution")?,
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
            out.set_item(
                key,
                deep_copy_helper_value(py, &item, max_depth, depth + 1)?,
            )?;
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
        return Ok(
            pyo3::types::PySet::new(py, value.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
                .into_any()
                .unbind(),
        );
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
    let held = saved.cast::<PyDict>().ok().filter(|held| {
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
        if !engine
            .getattr("_terminal_candidate_reveto_used")?
            .is_truthy()?
        {
            engine.setattr("_terminal_candidate_reveto_used", true)?;
            let forced = corrective
                .clone()
                .unwrap_or_else(|| loop_decisions::TERMINAL_CANDIDATE_REVETO_FALLBACK.to_string());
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
    Ok(PyString::new(
        py,
        &loop_decisions::circuit_breaker_corrective_text(&tool_name),
    )
    .into_any()
    .unbind())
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
            dispatch
                .getattr("DispatchErrorKind")?
                .getattr("execution")?,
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
    py.import("protocore.runtime.longfile_convergence")?
        .call_method(
            "observe_tool_result",
            (&engine, &tool_call, &content),
            Some(&kwargs),
        )?;
    py.import("protocore.runtime.run_tool_preconditions")?
        .call_method(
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
        let shown = |value: &Bound<'_, PyAny>| -> PyResult<String> { value.repr()?.extract() };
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
            let typed =
                exc.is_instance(&py.import("protocore.contracts.llm")?.getattr("LLMError")?)?;
            let kind = if typed {
                kind.clone()
            } else {
                let name = exc.get_type().name()?.extract::<String>()?;
                let detail = exc.str()?.extract::<String>()?;
                warn_with(
                    py,
                    &format!(
                        "DIAG query.internal_error run={} tenant={} turn={} exception={name} message={detail}",
                        run_id_of(engine)?,
                        cfg(engine)?.getattr("tenant_id")?.str()?,
                        turn_id_of(engine)?
                    ),
                    &exc,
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
            let change = emit_state_change(
                py,
                engine.clone(),
                from_state,
                failed.bind(py).clone(),
                &kind,
            )?;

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
                        error_payload.insert(key.to_string(), Value::Bool(value.is_truthy()?));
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
    let hooks = engine
        .getattr("hooks")
        .ok()
        .filter(|value| !value.is_none());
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
                .call_method("list", (cfg(engine)?.getattr("tenant_id")?,), Some(&kwargs))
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
#[pyclass(
    frozen,
    subclass,
    name = "_HookMatchPredicate",
    module = "protocore.runtime.query"
)]
pub(crate) struct HookMatchPredicate {
    matchers: Option<Vec<IndexMap<String, Value>>>,
}

#[pymethods]
impl HookMatchPredicate {
    fn __call__(&self, py: Python<'_>, tool_name: &str) -> PyResult<bool> {
        let Some(matchers) = &self.matchers else {
            return Ok(true);
        };
        let patterns = PythonRePatterns::new(py);
        for declared in matchers {
            if loop_decisions::hook_matchers_could_match_tool_with(declared, tool_name, &patterns)?
            {
                return Ok(true);
            }
        }
        Ok(false)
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
            semaphore
                .bind(py)
                .call_method0("acquire")
                .map(Bound::unbind)
        })?;
        await_py(&driven_shared, taking).await?;
        let outcome = async {
            let taking =
                Python::attach(|py| budget.bind(py).call_method0("acquire").map(Bound::unbind))?;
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
            let releasing =
                Python::attach(|py| permit.bind(py).call_method0("release").map(Bound::unbind))?;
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
                dispatch
                    .getattr("DispatchErrorKind")?
                    .getattr("execution")?,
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
        kwargs.set_item(
            "visibility_policy",
            engine.getattr("effective_tool_policy")?,
        )?;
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
        Ok(
            PyTuple::new(py, [events.bind(py).clone(), outcome.bind(py).clone()])?
                .into_any()
                .unbind(),
        )
    })
}

/// The callback a dispatch admits its evidence through.
#[pyclass(
    frozen,
    subclass,
    name = "_AdmitEvidence",
    module = "protocore.runtime.query"
)]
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
        kwargs.set_item(
            "visibility_policy",
            engine.getattr("effective_tool_policy")?,
        )?;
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
        let call_id: String = Python::attach(|py| tool_call.bind(py).getattr("id")?.extract())?;
        let tool_name: String = Python::attach(|py| tool_call.bind(py).getattr("name")?.extract())?;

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
                let envelope = withheld_event(py, engine, &call_id, "terminal_only", &message)?;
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
            let hinted = tool_result_content_with_finalization_hint(refused.get_item(1)?.clone())?;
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
            if let Some(corrective_text) = corrective_text.filter(|text: &String| !text.is_empty())
            {
                let (envelope, message) = Python::attach(|py| -> PyResult<(Py<PyAny>, String)> {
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
            pre_dispatch_terminal_verify_applies(held.bind(py).clone(), tool_call.bind(py).clone())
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
                        if corrective.is_some() {
                            "veto"
                        } else {
                            "no_veto"
                        },
                        observed_ref_ledger_size(engine.clone())?
                    ),
                )?;
                Ok(corrective)
            })?;
            if let Some(corrective) = corrective {
                let (envelope, message) = Python::attach(|py| -> PyResult<(Py<PyAny>, String)> {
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

        let dispatcher = Python::attach(|py| ensure_tool_dispatcher(py, held.bind(py).clone()))?;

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
                let fresh = py.import("protocore.runtime.intent")?.call_method(
                    "commit_intent",
                    (),
                    Some(&kwargs),
                )?;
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
                let envelope = Python::attach(|py| -> PyResult<Py<PyAny>> {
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

        let (mut buffered, mut outcome) = run_dispatcher(
            driven_shared,
            &held,
            &dispatcher,
            &tool_call,
            &ctx,
            preapproved,
        )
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
                let fired = bind.call_method1("fire_typed_hook", (engine, "after_tool", hooked))?;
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
                usage_kwargs.set_item("operation_id", settled.bind(py).getattr("operation_id")?)?;
                let usage = bind.call_method("commit_usage", (engine,), Some(&usage_kwargs))?;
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
            let taking =
                Python::attach(|py| permit.bind(py).call_method0("reacquire").map(Bound::unbind))?;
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
                held.bind(py)
                    .call_method1("forget_tool_name", (&call_id,))?;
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
            Ok(finished
                .bind(py)
                .getattr("approval_required")?
                .is_truthy()?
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
                    held.bind(py)
                        .call_method1("forget_tool_name", (&call_id,))?;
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
                let updated = py.import("dataclasses")?.call_method(
                    "replace",
                    (finished.bind(py),),
                    Some(&kwargs),
                )?;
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
                    buffered
                        .iter()
                        .map(|item| item.bind(py))
                        .collect::<Vec<_>>(),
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
            py.import("protocore.runtime.longfile_convergence")?
                .call_method(
                    "observe_tool_result",
                    (engine, call, byte_result_content.bind(py)),
                    Some(&kwargs),
                )?;
            // Fed the annotated body, because the failure reason quotes what
            // the model saw, warnings and all.
            let kwargs = PyDict::new(py);
            kwargs.set_item("is_error", is_error)?;
            py.import("protocore.runtime.run_tool_preconditions")?
                .call_method(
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
            let corrective = circuit_breaker_track_and_maybe_trip(
                py,
                engine.clone(),
                call.clone(),
                outcome.clone(),
            )?;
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
            let call_id = format!("toolu-longfile-salvage-{}-{}", run_id_of(engine)?, seq + 1);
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
            if engine
                .getattr("_longfile_voluntary_seal_used")?
                .is_truthy()?
            {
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
            let call_id = format!("toolu-longfile-seal-{}-{}", run_id_of(engine)?, seq + 1);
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
            let flag = Python::attach(|py| {
                false
                    .into_pyobject(py)
                    .map(|v| v.to_owned().into_any().unbind())
            })?;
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
            let flag = Python::attach(|py| {
                false
                    .into_pyobject(py)
                    .map(|v| v.to_owned().into_any().unbind())
            })?;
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
        let flag = Python::attach(|py| {
            true.into_pyobject(py)
                .map(|v| v.to_owned().into_any().unbind())
        })?;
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
        let call_id: String = Python::attach(|py| tool_call.bind(py).getattr("id")?.extract())?;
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
            Ok(Some(engine.call_method0("_persist_snapshot")?.unbind()))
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
        let tool = engine
            .getattr("tools")?
            .call_method1("get", (&tool_name,))?;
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
    if final_kind.eq(outcome.getattr("error_kind")?)?
        && final_message.eq(outcome.getattr("content")?)?
    {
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
#[pyclass(
    subclass,
    name = "_StreamAttemptResult",
    module = "protocore.runtime.query"
)]
pub(crate) struct StreamAttemptResult {
    #[pyo3(get, set)]
    finish_reason: Option<String>,
    #[pyo3(get, set)]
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

    /// The fragments the text arrived in, before they are joined.
    ///
    /// A caller checking that a long stream did not turn into repeated
    /// concatenation looks at the pieces rather than the result.
    #[getter]
    fn _text_fragments(&self) -> Vec<String> {
        self.text_fragments.clone()
    }

    #[setter]
    fn set__text_fragments(&mut self, fragments: Vec<String>) {
        self.text_fragments = fragments;
    }

    /// The fragments the reasoning arrived in, before they are joined.
    #[getter]
    fn _reasoning_fragments(&self) -> Vec<String> {
        self.reasoning_fragments.clone()
    }

    #[setter]
    fn set__reasoning_fragments(&mut self, fragments: Vec<String>) {
        self.reasoning_fragments = fragments;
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
    let Some((narration, answer)) = loop_decisions::settled_narration_split(&rc, &held, complete)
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
pub(crate) fn usage_int(usage: &IndexMap<String, Value>, keys: &[&str]) -> i64 {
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
        let mut max_output_tokens = 1.max((max_context * rc.llm_output_max_tokens_ratio) as i64);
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
        prepared.set_item(
            "surface",
            tool_surface_advertised_payload(py, engine.clone(), context.clone())?,
        )?;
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
    let announced = Python::attach(|py| -> PyResult<Py<PyAny>> {
        Ok(prepared.bind(py).get_item("announced")?.unbind())
    })?;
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
        let delta: ProviderDelta = Python::attach(|py| read_model(item.bind(py), "ProviderDelta"))?;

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
                        result
                            .bind(py)
                            .call_method1("append_reasoning", (&content,))?;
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
                        kwargs
                            .set_item("name", engine.call_method1("tool_name_for", (call_id,))?)?;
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
                        kwargs
                            .set_item("truncated_by_output_cap", delta.truncated_by_output_cap)?;
                        kwargs.set_item("args_partial_truncated", delta.args_partial_truncated)?;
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

// ---------------------------------------------------------------------------
// one assistant message, and every round of tools it asks for
// ---------------------------------------------------------------------------

/// Put everything one generator produces on the wire.
async fn forward_all(shared: &Shared, generator: Py<PyAny>) -> PyResult<()> {
    let iterator = Python::attach(|py| aiter_of(generator.bind(py)));
    while let Some(item) = next_item(shared, &iterator).await? {
        emit(shared, item).await?;
    }
    Ok(())
}

/// The wire name of an envelope's type.
fn event_name(envelope: &Bound<'_, PyAny>) -> PyResult<String> {
    let kind = envelope.getattr("type")?;
    match kind.getattr("value") {
        Ok(value) => value.str()?.extract(),
        Err(_) => kind.str()?.extract(),
    }
}

/// Record that this call is waiting on someone, and stop the turn.
async fn hold_for_approval(shared: &Shared, engine: &Py<PyAny>, call_id: &str) -> PyResult<()> {
    let persisting = Python::attach(|py| {
        let engine = engine.bind(py);
        engine.call_method1("mark_pending_approval", (call_id,))?;
        engine.call_method1("transition_to", (loop_state(py, "AWAITING")?,))?;
        engine.call_method0("_persist_snapshot").map(Bound::unbind)
    })?;
    await_py(shared, persisting).await?;
    Ok(())
}

/// Dispatch one call, stopping at the first that needs approval.
///
/// Returns whether the turn is now waiting. Every serial dispatch site in the
/// loop has this shape, so they share it rather than restating the invariant
/// four times and drifting.
async fn forward_one_dispatch(
    shared: &Shared,
    engine: &Py<PyAny>,
    tool_call: &Py<PyAny>,
) -> PyResult<bool> {
    let generator = Python::attach(|py| {
        dispatch_tool(
            py,
            engine.bind(py).clone(),
            tool_call.bind(py).clone(),
            false,
            false,
            None,
            false,
        )
    })?;
    let iterator = Python::attach(|py| aiter_of(generator.bind(py)));
    let call_id: String = Python::attach(|py| tool_call.bind(py).getattr("id")?.extract())?;
    while let Some(item) = next_item(shared, &iterator).await? {
        let pending = Python::attach(|py| {
            Ok::<bool, PyErr>(event_name(item.bind(py))? == "tool_call_pending")
        })?;
        if pending {
            hold_for_approval(shared, engine, &call_id).await?;
            emit(shared, item).await?;
            return Ok(true);
        }
        emit(shared, item).await?;
    }
    Ok(false)
}

/// Whether this call's result in the transcript ended the run.
fn result_is_terminal(engine: &Py<PyAny>, call_id: &str) -> PyResult<bool> {
    Python::attach(|py| history_tool_result_is_terminal(engine.bind(py).clone(), call_id))
}

/// Pair every call that never got a result, so what is stored stays valid.
fn pair_dangling(engine: &Py<PyAny>) -> PyResult<()> {
    Python::attach(|py| -> PyResult<()> {
        pair_dangling_calls(py, engine.bind(py))?;
        Ok(())
    })
}

/// Close the run the way a model that chose to stop deserves.
async fn finish_voluntarily(shared: &Shared, engine: &Py<PyAny>) -> PyResult<()> {
    let sealing =
        Python::attach(|py| maybe_seal_longfile_at_voluntary_finish(py, engine.bind(py).clone()))?;
    forward_all(shared, sealing).await?;
    let completing = Python::attach(|py| emit_voluntary_completion(py, engine.bind(py).clone()))?;
    forward_all(shared, completing).await?;
    Python::attach(|py| -> PyResult<()> {
        engine
            .bind(py)
            .call_method1("transition_to", (loop_state(py, "COMPLETED")?,))?;
        Ok(())
    })
}

/// Advance the stall clock, and say whether the next tool is now forced.
async fn drive_convergence(shared: &Shared, engine: &Py<PyAny>) -> PyResult<bool> {
    let generator =
        Python::attach(|py| maybe_drive_longfile_convergence(py, engine.bind(py).clone()))?;
    let iterator = Python::attach(|py| aiter_of(generator.bind(py)));
    let mut forced = false;
    while let Some(item) = next_item(shared, &iterator).await? {
        let flag = Python::attach(|py| -> PyResult<Option<bool>> {
            let item = item.bind(py);
            if item.is_instance_of::<pyo3::types::PyBool>() {
                return Ok(Some(item.is_truthy()?));
            }
            Ok(None)
        })?;
        match flag {
            Some(decided) => forced = decided,
            None => emit(shared, item).await?,
        }
    }
    Ok(forced)
}

/// Give up on this turn without dispatching anything else.
async fn cancel_teardown(shared: &Shared, engine: &Py<PyAny>) -> PyResult<()> {
    let generator =
        Python::attach(|py| emit_dispatch_cancel_teardown(py, engine.bind(py).clone()))?;
    forward_all(shared, generator).await
}

/// Rebuild the payload the next stream is opened with.
async fn rebuilt_context(shared: &Shared, engine: &Py<PyAny>) -> PyResult<Py<PyAny>> {
    let rebuilding =
        Python::attach(|py| rebuild_context_for_recovery(py, engine.bind(py).clone()))?;
    await_py(shared, rebuilding).await
}

/// End the run on an upstream failure, with the reason it failed.
async fn llm_terminal(
    shared: &Shared,
    engine: &Py<PyAny>,
    error: &Py<PyAny>,
    kind: &str,
) -> PyResult<()> {
    let generator = Python::attach(|py| {
        emit_llm_terminal(py, engine.bind(py).clone(), error.bind(py).clone(), kind)
    })?;
    forward_all(shared, generator).await
}

/// Build one of the runtime's own error objects.
fn runtime_error(py: Python<'_>, class_name: &str, message: &str) -> PyResult<Py<PyAny>> {
    Ok(py
        .import("protocore.contracts.llm")?
        .getattr(class_name)?
        .call1((message,))?
        .unbind())
}

/// Whether the run is stopping, read at a point a stop could have landed.
fn stop_requested(engine: &Py<PyAny>) -> PyResult<bool> {
    Python::attach(|py| engine.bind(py).getattr("stop_requested")?.is_truthy())
}

/// Start the wind-down for one of the bounds that reaches it.
///
/// Returns the envelopes it produced, or `None` when the wind-down is
/// unavailable — disabled, or already spent — which is what every caller
/// branches on to fall through to its own terminal.
fn enter_wind_down(engine: &Py<PyAny>, cause: &str) -> PyResult<Option<Vec<Py<PyAny>>>> {
    Python::attach(|py| -> PyResult<Option<Vec<Py<PyAny>>>> {
        let entered = enter_soft_stop(py, engine.bind(py).clone(), cause)?;
        let entered = entered.bind(py);
        if !entered.is_truthy()? {
            return Ok(None);
        }
        Ok(Some(
            entered
                .try_iter()?
                .map(|item| item.map(Bound::unbind))
                .collect::<PyResult<Vec<_>>>()?,
        ))
    })
}

/// The turns the wind-down is given, from where the run has got to.
fn wind_down_budget(engine: &Py<PyAny>, assistant_message_idx: i64) -> PyResult<i64> {
    // A budget past i64::MAX is one the run never reaches.
    Python::attach(|py| soft_stop_turn_budget(engine.bind(py).clone(), assistant_message_idx))
        .map(|budget| i64::try_from(budget).unwrap_or(i64::MAX))
}

/// One wind-down entry, complete with what every caller does after it.
///
/// The bounds differ in what starts them and in what they fall through to;
/// what they do once started is the same, and this is that.
async fn wind_down(
    shared: &Shared,
    engine: &Py<PyAny>,
    cause: &str,
    assistant_message_idx: i64,
    max_messages: &mut i64,
    current_context: &mut Py<PyAny>,
) -> PyResult<bool> {
    let Some(envelopes) = enter_wind_down(engine, cause)? else {
        return Ok(false);
    };
    for envelope in envelopes {
        emit(shared, envelope).await?;
    }
    *max_messages = wind_down_budget(engine, assistant_message_idx)?;
    let persisting = Python::attach(|py| {
        engine
            .bind(py)
            .call_method0("_persist_snapshot")
            .map(Bound::unbind)
    })?;
    await_py(shared, persisting).await?;
    *current_context = rebuilt_context(shared, engine).await?;
    Ok(true)
}

/// Drive the assistant-message loop for one user input.
///
/// It iterates: open a stream, put the deltas on the wire, dispatch what the
/// model asked for, re-open the stream with the results, and again — until the
/// model finishes with no calls, until a call is waiting on approval, until
/// the turn budget is spent, or until the provider fails in a way nothing here
/// can recover from.
///
/// The body is an explicit loop with a counter rather than recursion, so that
/// endless tool calls run into the turn budget rather than the interpreter's
/// own stack. Each round of it is one assistant message.
#[pyfunction]
#[pyo3(name = "_stream_one_assistant_message")]
fn stream_one_assistant_message(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
    context: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let context = context.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move { drive_assistant_message(&driven_shared, &held, context).await };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

#[allow(clippy::cognitive_complexity)]
async fn drive_assistant_message(
    shared: &Shared,
    held: &Py<PyAny>,
    context: Py<PyAny>,
) -> PyResult<()> {
    let mut assistant_message_idx: i64 = 0;
    let mut max_messages: i64 = Python::attach(|py| -> PyResult<i64> {
        Ok(rc_snapshot(held.bind(py))?.max_turns_per_run)
    })?;
    let mut current_context = context;
    let mut previous_tool_results_ready_at: Option<f64> = None;
    let mut terminal_nudge_used = false;
    // When the wind-down is started by a typed provider failure, the error and
    // its terminal kind are held here. If the run then reaches a completion
    // with no answer, that error is what it reports rather than completing
    // silently. It is not consulted on any path that produced an answer.
    let mut stored_stream_error: Option<(Py<PyAny>, String)> = None;

    'outer: loop {
        let reloading = Python::attach(|py| reload_live_control(py, held.bind(py).clone()))?;
        await_py(shared, reloading).await?;
        let placing = Python::attach(|py| maybe_place_background_wakes(py, held.bind(py).clone()))?;
        let wake_ids = await_py(shared, placing).await?;
        if Python::attach(|py| wake_ids.bind(py).is_truthy())? {
            let envelope = Python::attach(|py| {
                event(
                    py,
                    EventType::BackgroundWake,
                    &run_id_of(held.bind(py))?,
                    payload(vec![("task_ids", py_to_value(wake_ids.bind(py))?)]),
                )
            })?;
            emit(shared, envelope).await?;
        }
        // The cumulative tool-call budget: the bound that fires first on a run
        // that is working rather than spiralling, and the one that used to do
        // nothing. It appended a paragraph of English asking the agent to wrap
        // up, said in the same breath that tools still ran, and the agent made
        // another eighteen calls. Reaching it starts the wind-down, so the NEXT
        // turn has no tools to make a nineteenth call with.
        if Python::attach(|py| tool_call_budget_reached(held.bind(py).clone()))?
            && wind_down(
                shared,
                held,
                CAUSE_TOOL_CALL_BUDGET,
                assistant_message_idx,
                &mut max_messages,
                &mut current_context,
            )
            .await?
        {
            continue 'outer;
        }

        // The cumulative output-token budget. A spiral that re-emits a large
        // truncated call burns output every round and, with the transcript
        // growing, eventually reaches the provider's own ceiling. Reaching it
        // starts the wind-down; reaching it AGAIN, with the wind-down already
        // running and out of turns, fails the run before it degrades into that
        // ceiling. A budget of zero disables the guard.
        let over_output_budget = Python::attach(|py| -> PyResult<Option<(i64, i64)>> {
            let engine = held.bind(py);
            let budget = rc_snapshot(engine)?.run_max_output_tokens_budget;
            if budget <= 0 || engine.getattr("is_terminal")?.is_truthy()? {
                return Ok(None);
            }
            let spent: i64 = engine
                .getattr("total_usage")?
                .getattr("output_tokens")?
                .extract()?;
            if spent <= budget {
                return Ok(None);
            }
            warn(
                py,
                &format!(
                    "DIAG query.run_output_token_budget_exhausted run={} tenant={} output_tokens={spent} budget={budget} turn={assistant_message_idx}",
                    run_id_of(engine)?,
                    cfg(engine)?.getattr("tenant_id")?.str()?
                ),
            )?;
            Ok(Some((spent, budget)))
        })?;
        if let Some((spent, budget)) = over_output_budget {
            if wind_down(
                shared,
                held,
                CAUSE_OUTPUT_TOKEN_BUDGET,
                assistant_message_idx,
                &mut max_messages,
                &mut current_context,
            )
            .await?
            {
                continue 'outer;
            }
            let error = Python::attach(|py| {
                runtime_error(
                    py,
                    "MaxOutputTokensExhausted",
                    &format!(
                        "run_max_output_tokens_budget exhausted ({spent} > {budget} output tokens) — terminating before the context-length ceiling"
                    ),
                )
            })?;
            llm_terminal(shared, held, &error, "run_output_token_budget_exhausted").await?;
            return Ok(());
        }

        // A run-level precondition that burnt its attempt budget ends the run.
        // Checked at the top of every round — before another attempt is spent,
        // and before the run can reach any completion — because a caller who
        // asked for a precondition and did not get one has been lied to, and
        // answering anyway is exactly what this exists to prevent. Inert for a
        // run that carries none.
        let exhausted = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            Ok(py
                .import("protocore.runtime.run_tool_preconditions")?
                .call_method1("is_exhausted", (engine,))?
                .is_truthy()?
                && !engine.getattr("is_terminal")?.is_truthy()?)
        })?;
        if exhausted {
            let generator =
                Python::attach(|py| emit_tool_precondition_terminal(py, held.bind(py).clone()))?;
            forward_all(shared, generator).await?;
            return Ok(());
        }

        // The hard cap on assistant messages inside one turn. The run's own
        // turn count advances once per call into it; without this counter a
        // model emitting endless tool calls would exhaust the interpreter's
        // stack before the cap could fire.
        assistant_message_idx += 1;
        if assistant_message_idx > max_messages {
            // The turn budget is spent. The first time here starts the
            // wind-down: the model is told, its tools are taken away, and it
            // gets a few turns to write the answer it has the evidence for.
            if wind_down(
                shared,
                held,
                CAUSE_MAX_TURNS,
                assistant_message_idx,
                &mut max_messages,
                &mut current_context,
            )
            .await?
            {
                continue 'outer;
            }

            // The second time: the wind-down was given its turns and produced
            // nothing, or it is off. If a typed stream failure started it and
            // the run is still unanswered, that failure is the run's outcome —
            // surfacing it beats completing silently on a budget the failure is
            // the reason for running out of. Only if the wind-down produced
            // nothing, though: one that got the model to write its answer did
            // the job it exists for, and re-raising over that answer would
            // throw the recovery away and report a run that answered as one
            // that failed.
            if let Some((error, kind)) = &stored_stream_error
                && !run_is_answered(held)?
            {
                llm_terminal(shared, held, error, kind).await?;
                return Ok(());
            }

            // Exhaustion, not a completion. This goes to the FAILURE terminal
            // so the accounting downstream does not score a run that ran out of
            // budget as a green one. A run that got here THROUGH the wind-down
            // says so rather than naming the turn cap: it was told to stop and
            // given turns to finish in, which is a different fact about the run
            // than simply running out of them.
            //
            // The transition happens BEFORE the stop envelope, which is the
            // contract every other failure site follows: the consumer reads the
            // run's state while handling that envelope, and this generator is
            // suspended for the whole of that, so a transition placed after the
            // yield only runs on the next pull — by which time the consumer has
            // already scored the run.
            //
            // A call the budget-exhausted turn appended and never dispatched is
            // paired first: otherwise what is stored carries an unanswered call
            // and the wire repair fills an opaque placeholder in on every later
            // request, which a reader cannot tell from something the model
            // actually said.
            let closing = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>, Py<PyAny>)> {
                let engine = held.bind(py);
                let from_state = engine.getattr("state")?;
                pair_dangling_calls(py, engine)?;
                let soft_stop = py.import("protocore.runtime.soft_stop")?;
                let stopped = soft_stop.call_method1("is_armed", (engine,))?.is_truthy()?;
                let finalized = soft_stop.call_method1("finalize", (engine,))?;
                let cancelled = loop_state(py, "FAILED")?;
                let change = emit_state_change(
                    py,
                    engine.clone(),
                    from_state,
                    cancelled.bind(py).clone(),
                    if stopped {
                        "soft_stop_exhausted"
                    } else {
                        "max_turns_exhausted"
                    },
                )?;
                let stop_reason: String = if stopped {
                    soft_stop.getattr("STOP_REASON")?.extract()?
                } else {
                    "max_turns".to_string()
                };
                let stop = event(
                    py,
                    EventType::MessageStop,
                    &run_id_of(engine)?,
                    payload(vec![
                        ("turn_id", Value::from(turn_id_of(engine)?)),
                        ("stop_reason", Value::from(stop_reason)),
                    ]),
                )?;
                Ok((finalized.unbind(), change, stop))
            })?;
            let (finalized, change, stop) = closing;
            if !Python::attach(|py| finalized.bind(py).is_none()) {
                emit(shared, finalized).await?;
            }
            Python::attach(|py| -> PyResult<()> {
                held.bind(py)
                    .call_method1("transition_to", (loop_state(py, "FAILED")?,))?;
                Ok(())
            })?;
            emit(shared, change).await?;
            emit(shared, stop).await?;
            return Ok(());
        }

        // The wall clock. The failure this guards: the run produced a good
        // answer and was killed by something outside it before it got round to
        // delivering. Reaching the deadline minus its slack starts the same
        // wind-down the turn and token budgets start — one mechanism, so "the
        // run was cut short" reads the same in the transcript whichever bound
        // did it. Its arming latch is durable, so a run resumed near or past
        // its deadline does not start a second one.
        if Python::attach(|py| terminal_deadline_reached(py, held.bind(py).clone()))?
            && wind_down(
                shared,
                held,
                CAUSE_DEADLINE,
                assistant_message_idx,
                &mut max_messages,
                &mut current_context,
            )
            .await?
        {
            continue 'outer;
        }

        // The recovery budgets are per message, not per run.
        Python::attach(|py| -> PyResult<()> {
            held.bind(py).call_method0("reset_recovery_state")?;
            Ok(())
        })?;

        // This round's wire id, and its block numbering, before anything of
        // this round is emitted. Every frame this round produces reads the same
        // id, so none is orphaned from its round. The first round was already
        // opened before the strategy's own step, so that step and this round's
        // start share one id; only later rounds advance here.
        if assistant_message_idx > 1 {
            Python::attach(|py| -> PyResult<()> {
                held.bind(py).call_method0("begin_wire_round")?;
                Ok(())
            })?;
        }

        let start = Python::attach(|py| {
            let engine = held.bind(py);
            event(
                py,
                EventType::MessageStart,
                &run_id_of(engine)?,
                payload(vec![
                    ("turn_id", Value::from(turn_id_of(engine)?)),
                    (
                        "model",
                        py_to_value(&engine.getattr("effective_model_name")?)?,
                    ),
                    ("role", Value::from("assistant")),
                ]),
            )
        })?;
        emit(shared, start).await?;

        let mut pending_tool_calls: Vec<Py<PyAny>> = Vec::new();
        let mut history_tool_calls: Vec<Py<PyAny>> = Vec::new();
        let mut text_buffer = String::new();
        let mut reasoning_buffer = String::new();
        let mut stream_result: Py<PyAny> = Python::attach(|py| py.None());
        let mut tool_results_ready_at: Option<f64> = None;

        let mut terminal_yielded = false;
        // Set when an exhaustion inside the stream loop started the wind-down
        // instead of going terminal. Checked right after that loop, so the
        // OUTER loop iterates with the notice already in the transcript.
        let mut backstop_armed = false;
        // The inner loop is what lets a stream be re-opened after a recovery:
        // an oversized prompt, a provider stepped down or retried, or an output
        // cap reached inside the round's own budget.
        'inner: loop {
            stream_result = Python::attach(|py| -> PyResult<Py<PyAny>> {
                Ok(Py::new(py, StreamAttemptResult::new(py)?)?.into_any())
            })?;
            tool_results_ready_at = previous_tool_results_ready_at;
            previous_tool_results_ready_at = None;
            let transform = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let engine = held.bind(py);
                let hooked = PyDict::new(py);
                hooked.set_item("history_len", history_messages(engine)?.len())?;
                Ok(py
                    .import("protocore.runtime.correctness_bind")?
                    .call_method1("fire_typed_hook", (engine, "transform_context", hooked))?
                    .get_item(1)?
                    .unbind())
            })?;
            if !Python::attach(|py| transform.bind(py).is_none()) {
                emit(shared, transform).await?;
            }

            let streamed = drive_stream(
                shared,
                held,
                &current_context,
                &stream_result,
                tool_results_ready_at,
            )
            .await;
            match streamed {
                Ok(()) => {
                    let usage = Python::attach(|py| -> PyResult<Py<PyAny>> {
                        let engine = held.bind(py);
                        let retrying: i64 =
                            engine.getattr("_transient_stream_retry_count")?.extract()?;
                        let usage = engine.getattr("total_usage")?;
                        let kwargs = PyDict::new(py);
                        kwargs
                            .set_item("kind", if retrying > 0 { "retry" } else { "inference" })?;
                        kwargs.set_item("input_tokens", usage.getattr("this_turn_input")?)?;
                        kwargs.set_item("output_tokens", usage.getattr("this_turn_output")?)?;
                        kwargs.set_item("success", true)?;
                        Ok(py
                            .import("protocore.runtime.correctness_bind")?
                            .call_method("commit_usage", (engine,), Some(&kwargs))?
                            .unbind())
                    })?;
                    if !Python::attach(|py| usage.bind(py).is_none()) {
                        emit(shared, usage).await?;
                    }
                }
                Err(err) => {
                    let recovered = handle_stream_failure(
                        shared,
                        held,
                        &stream_result,
                        err,
                        assistant_message_idx,
                        &mut max_messages,
                        &mut current_context,
                        &mut stored_stream_error,
                    )
                    .await?;
                    match recovered {
                        StreamFailure::Restream => continue 'inner,
                        StreamFailure::WindDown => {
                            backstop_armed = true;
                            break 'inner;
                        }
                        StreamFailure::Terminal => {
                            terminal_yielded = true;
                            break 'inner;
                        }
                        StreamFailure::Returned => return Ok(()),
                    }
                }
            }

            match recover_truncation(
                shared,
                held,
                &stream_result,
                assistant_message_idx,
                &mut max_messages,
                &mut current_context,
            )
            .await?
            {
                Truncation::None => {}
                Truncation::Restream => continue 'inner,
                Truncation::WindDown => {
                    backstop_armed = true;
                    break 'inner;
                }
                Truncation::Terminal => {
                    terminal_yielded = true;
                    break 'inner;
                }
                Truncation::Returned => return Ok(()),
            }

            // The stream completed. Collect what it produced and leave the
            // recovery loop.
            let collected = Python::attach(|py| -> PyResult<(Vec<Py<PyAny>>, String, String)> {
                let result = stream_result.bind(py);
                let calls: Vec<Py<PyAny>> = result
                    .getattr("tool_calls")?
                    .try_iter()?
                    .map(|item| item.map(Bound::unbind))
                    .collect::<PyResult<Vec<_>>>()?;
                Ok((
                    calls,
                    result.getattr("text_buffer")?.extract()?,
                    result.getattr("reasoning_buffer")?.extract()?,
                ))
            })?;
            history_tool_calls = Python::attach(|py| {
                collected
                    .0
                    .iter()
                    .map(|item| item.clone_ref(py))
                    .collect::<Vec<_>>()
            });
            pending_tool_calls = collected.0;
            text_buffer = collected.1;
            reasoning_buffer = collected.2;
            let guard = Python::attach(|py| {
                apply_stream_loop_guard(py, held.bind(py).clone(), stream_result.bind(py).clone())
            })?;
            if !Python::attach(|py| guard.bind(py).is_none()) {
                let reread = Python::attach(|py| -> PyResult<(String, String, bool)> {
                    let engine = held.bind(py);
                    let result = stream_result.bind(py);
                    let nudges: i64 = engine.getattr("_loop_guard_nudge_count")?.extract()?;
                    Ok((
                        result.getattr("text_buffer")?.extract()?,
                        result.getattr("reasoning_buffer")?.extract()?,
                        nudges > rc_snapshot(engine)?.loop_guard_nudge_max,
                    ))
                })?;
                text_buffer = reread.0;
                reasoning_buffer = reread.1;
                emit(shared, guard).await?;
                if reread.2 {
                    pending_tool_calls = Vec::new();
                }
            }
            let blocked = Python::attach(|py| -> PyResult<(Vec<Py<PyAny>>, Vec<Py<PyAny>>)> {
                let calls = PyList::new(
                    py,
                    pending_tool_calls
                        .iter()
                        .map(|item| item.bind(py))
                        .collect::<Vec<_>>(),
                )?;
                let blocked = block_identical_tools(py, held.bind(py).clone(), calls.into_any())?;
                let blocked = blocked.bind(py);
                Ok((
                    blocked
                        .get_item(0)?
                        .try_iter()?
                        .map(|item| item.map(Bound::unbind))
                        .collect::<PyResult<Vec<_>>>()?,
                    blocked
                        .get_item(1)?
                        .try_iter()?
                        .map(|item| item.map(Bound::unbind))
                        .collect::<PyResult<Vec<_>>>()?,
                ))
            })?;
            for envelope in blocked.1 {
                emit(shared, envelope).await?;
            }
            pending_tool_calls = blocked.0;
            Python::attach(|py| -> PyResult<()> {
                stream_result.bind(py).setattr(
                    "tool_calls",
                    PyList::new(
                        py,
                        history_tool_calls
                            .iter()
                            .map(|item| item.bind(py))
                            .collect::<Vec<_>>(),
                    )?,
                )
            })?;
            break 'inner;
        }

        if terminal_yielded {
            return Ok(());
        }
        // An exhaustion inside the stream loop started the wind-down. Restart
        // the outer loop so the next assistant turn streams with the notice in
        // the transcript and the narrowed surface in force.
        if backstop_armed {
            continue 'outer;
        }

        // A real stream completed, so the transient-failure streak is broken
        // and any later, unrelated blip in this run gets a fresh retry budget.
        Python::attach(|py| {
            held.bind(py)
                .setattr("_transient_stream_retry_count", 0_i64)
        })?;

        match recover_empty_turn(
            shared,
            held,
            &stream_result,
            &text_buffer,
            &reasoning_buffer,
            pending_tool_calls.is_empty(),
            tool_results_ready_at.is_some(),
            assistant_message_idx,
            &mut max_messages,
            &mut current_context,
        )
        .await?
        {
            EmptyTurn::None => {}
            EmptyTurn::Restream => continue 'outer,
            EmptyTurn::Returned => return Ok(()),
        }

        // The turn's own assistant message.
        Python::attach(|py| -> PyResult<()> {
            let engine = held.bind(py);
            let result = stream_result.bind(py);
            let mut blocks: Vec<ContentBlock> = Vec::new();
            if !text_buffer.is_empty() {
                let cut: i64 = result.getattr("narration_prefix_chars")?.extract()?;
                blocks.extend(loop_decisions::split_answer_text_blocks(
                    &text_buffer,
                    usize::try_from(cut).unwrap_or(0),
                ));
            }
            let recorded = if history_tool_calls.is_empty() {
                &pending_tool_calls
            } else {
                &history_tool_calls
            };
            let dumped = PyDict::new(py);
            dumped.set_item("ensure_ascii", false)?;
            let json = py.import("json")?;
            for call in recorded {
                let call = call.bind(py);
                blocks.push(ContentBlock::ToolUse {
                    tool_call_id: call.getattr("id")?.extract()?,
                    name: call.getattr("name")?.extract()?,
                    arguments_json: json
                        .call_method("dumps", (call.getattr("arguments")?,), Some(&dumped))?
                        .extract()?,
                });
            }
            if blocks.is_empty() {
                return Ok(());
            }
            let mut metadata: IndexMap<String, Value> = IndexMap::new();
            let stopped: Option<String> = result.getattr("finish_reason")?.extract()?;
            let mut partial = false;
            for call in &pending_tool_calls {
                if call
                    .bind(py)
                    .getattr("args_partial_truncated")?
                    .is_truthy()?
                {
                    partial = true;
                    break;
                }
            }
            if stopped.as_deref() == Some("stop") && partial {
                metadata.insert(
                    PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY.to_string(),
                    Value::Bool(true),
                );
            }
            let turn = Message {
                role: MessageRole::Assistant,
                content_blocks: blocks,
                reasoning_content: if reasoning_buffer.is_empty() {
                    None
                } else {
                    Some(reasoning_buffer.clone())
                },
                created_at: utc_now(),
                metadata,
            };
            engine
                .getattr("history")?
                .call_method1("append", (message_to_py(py, turn)?,))?;
            Ok(())
        })?;

        match recover_partial_arguments(
            shared,
            held,
            &stream_result,
            &pending_tool_calls,
            &mut previous_tool_results_ready_at,
            &mut current_context,
        )
        .await?
        {
            PartialArgs::None => {}
            PartialArgs::Restream => continue 'outer,
            PartialArgs::Returned => return Ok(()),
        }

        // A clean turn clears the truncation streak, so a one-off early in the
        // run does not spend a slot for the rest of it.
        Python::attach(|py| {
            held.bind(py)
                .setattr("_tool_call_truncated_recovery_count", 0_i64)
        })?;

        if pending_tool_calls.is_empty() {
            match finish_without_tools(
                shared,
                held,
                &text_buffer,
                &reasoning_buffer,
                &stored_stream_error,
                &mut terminal_nudge_used,
                assistant_message_idx,
                &mut max_messages,
                &mut current_context,
            )
            .await?
            {
                NoTools::Restream => continue 'outer,
                NoTools::Returned => return Ok(()),
            }
        }

        // A stop that landed while this stream was emitting its calls breaks
        // the stream AFTER they were accumulated, so the branch above does not
        // fire and without this the loop would dispatch them — side effects
        // after the run was cancelled. This is the first of several such
        // checkpoints: the guarantee is repeated after the awaited hook
        // predicate and before each individual dispatch, so a stop landing in
        // any await gap cannot start a new tool.
        if stop_requested(held)? {
            cancel_teardown(shared, held).await?;
            return Ok(());
        }

        match dispatch_round(
            shared,
            held,
            &pending_tool_calls,
            assistant_message_idx,
            &mut max_messages,
        )
        .await?
        {
            Round::Approval => return Ok(()),
            Round::Cancelled => return Ok(()),
            Round::Terminal => {
                // A call the loop never reached is paired before the run
                // completes. The wire repair would fill an opaque placeholder
                // in so a re-stream does not fail, but what is stored would
                // carry the unanswered call and a reader would render a tool
                // call with no result.
                pair_dangling(held)?;
                finish_voluntarily(shared, held).await?;
                return Ok(());
            }
            Round::Continue => {}
        }

        previous_tool_results_ready_at = Some(Python::attach(|py| -> PyResult<f64> {
            py.import("time")?.call_method0("perf_counter")?.extract()
        })?);
        let stop = Python::attach(|py| {
            let engine = held.bind(py);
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
        emit(shared, stop).await?;

        // The results are in the transcript; before the next stream's payload
        // is built, compaction runs if the transcript has crossed its trigger
        // or its emergency cliff. Without this the loop rebuilds from the whole
        // transcript with no check at all, inflating every round until the
        // provider refuses. The batch just appended is exempt on top of the
        // keep window: the keep window protects only the trailing few messages,
        // so a wide parallel batch would otherwise have its earliest results
        // compacted in the same round that produced them.
        if Python::attach(|py| -> PyResult<bool> {
            Ok(rc_snapshot(held.bind(py))?.compaction_per_iteration_enabled)
        })? {
            let needed = Python::attach(|py| -> PyResult<Option<bool>> {
                let engine = held.bind(py);
                let emergency = rc_snapshot(engine)?.compaction_emergency_proactive_enabled
                    && engine
                        .call_method0("needs_emergency_compaction")?
                        .is_truthy()?;
                if emergency {
                    return Ok(Some(true));
                }
                if engine.call_method0("needs_compaction")?.is_truthy()? {
                    return Ok(Some(false));
                }
                Ok(None)
            })?;
            if let Some(emergency) = needed {
                let generator =
                    Python::attach(|py| {
                        let engine = held.bind(py);
                        let protect = protocore::runtime::context::compaction::
                        current_tool_batch_protect_index(&history_messages(engine)?)
                        .and_then(|index| i64::try_from(index).ok());
                        run_compaction(
                            py,
                            engine.clone(),
                            emergency,
                            if emergency {
                                "proactive_per_iteration_emergency".to_string()
                            } else {
                                "proactive_per_iteration".to_string()
                            },
                            protect,
                        )
                    })?;
                forward_all(shared, generator).await?;
                // A compaction that ran out of room fails the run, the same as
                // at the turn-start gate. Pair any unanswered call first so
                // what is stored stays valid.
                let failed = Python::attach(|py| -> PyResult<bool> {
                    let engine = held.bind(py);
                    Ok(engine
                        .getattr("state")?
                        .is(loop_state(py, "FAILED")?.bind(py)))
                })?;
                if failed {
                    let stop = Python::attach(|py| {
                        let engine = held.bind(py);
                        pair_dangling_calls(py, engine)?;
                        event(
                            py,
                            EventType::MessageStop,
                            &run_id_of(engine)?,
                            payload(vec![
                                ("turn_id", Value::from(turn_id_of(engine)?)),
                                ("stop_reason", Value::from("error")),
                            ]),
                        )
                    })?;
                    emit(shared, stop).await?;
                    return Ok(());
                }
            }
        }

        // The turn dispatched tools; advance the stall clock and, on a stall,
        // force the next tool. A forced turn at the message-budget boundary is
        // granted a slot, or the next round exceeds the budget and the forced
        // stream is killed before the model can answer it — the budget charged
        // and the transcript written, with nothing to show. No explicit restart
        // is needed: the loop iterates after the rebuild below.
        if drive_convergence(shared, held).await? {
            max_messages = max_messages.max(assistant_message_idx + 1);
        }

        let reloading = Python::attach(|py| reload_live_control(py, held.bind(py).clone()))?;
        await_py(shared, reloading).await?;
        let placing = Python::attach(|py| maybe_place_background_wakes(py, held.bind(py).clone()))?;
        let wake_ids = await_py(shared, placing).await?;
        if Python::attach(|py| wake_ids.bind(py).is_truthy())? {
            let envelope = Python::attach(|py| {
                event(
                    py,
                    EventType::BackgroundWake,
                    &run_id_of(held.bind(py))?,
                    payload(vec![("task_ids", py_to_value(wake_ids.bind(py))?)]),
                )
            })?;
            emit(shared, envelope).await?;
        }
        let steer = Python::attach(|py| inject_steer_into_history(py, held.bind(py).clone()))?;
        if !Python::attach(|py| steer.bind(py).is_none()) {
            emit(shared, steer).await?;
            let persisting = Python::attach(|py| persist_live_control(py, held.bind(py).clone()))?;
            await_py(shared, persisting).await?;
        }
        let catalog = Python::attach(|py| ensure_run_skill_catalog(py, held.bind(py).clone()))?;
        let catalog = await_py(shared, catalog).await?;
        current_context = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let engine = held.bind(py);
            let config = cfg(engine)?;
            let surface = PyDict::new(py);
            surface.set_item("tenant_id", config.getattr("tenant_id")?)?;
            surface.set_item("policy", engine.getattr("effective_tool_policy")?)?;
            let latest = engine.getattr("latest_user_message")?;
            surface.set_item(
                "query",
                if latest.is_none() {
                    py.None().into_bound(py)
                } else {
                    latest.getattr("text")?
                },
            )?;
            surface.set_item("top_k", rc_snapshot(engine)?.tool_retrieval_top_k)?;
            if latest.is_none() {
                surface.set_item("query", "")?;
            }
            let tools = PyList::new(
                py,
                engine
                    .getattr("tools")?
                    .call_method("compute_effective_surface", (), Some(&surface))?
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?;
            let next_history = llm_history(py, engine.clone())?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("history", next_history.bind(py).get_item(0)?)?;
            kwargs.set_item("tools", tools)?;
            kwargs.set_item(
                "system_prompt_sections",
                config.getattr("system_prompt_sections")?,
            )?;
            kwargs.set_item("skill_index_block", catalog.bind(py))?;
            kwargs.set_item("skills_loaded", engine.getattr("_skill_loaded_bundles")?)?;
            Ok(engine
                .getattr("context_manager")?
                .call_method("build_context", (), Some(&kwargs))?
                .unbind())
        })?;
    }
}
/// Whether this run has produced something a reader can take as its answer.
fn run_is_answered(engine: &Py<PyAny>) -> PyResult<bool> {
    Python::attach(|py| -> PyResult<bool> {
        let engine = engine.bind(py);
        Ok(history_has_terminal_tool_result(engine.clone())?
            || run_has_final_answer(engine.clone())?)
    })
}

/// What one stream failure left the loop to do.
enum StreamFailure {
    /// Recovered — open the stream again.
    Restream,
    /// The wind-down took it; the outer loop drives one more narrowed turn.
    WindDown,
    /// The run is over; the terminal is already on the wire.
    Terminal,
    /// The run is over and its completion was already driven.
    Returned,
}

/// Answer one stream failure the way that failure deserves.
///
/// Every branch first persists what the reader already saw: the partial turn
/// is durable before anything else happens to the run, so a reload never
/// contradicts a live view.
#[allow(clippy::too_many_arguments)]
async fn handle_stream_failure(
    shared: &Shared,
    held: &Py<PyAny>,
    stream_result: &Py<PyAny>,
    err: PyErr,
    assistant_message_idx: i64,
    max_messages: &mut i64,
    current_context: &mut Py<PyAny>,
    stored_stream_error: &mut Option<(Py<PyAny>, String)>,
) -> PyResult<StreamFailure> {
    // Every handler below answers an `except Exception`. A cancellation is not
    // one: it is raised into the turn to end it, and treating it as a crash
    // would report an internal error and wind the run up as failed where the
    // reference lets the cancellation travel out to whoever asked for it.
    if !Python::attach(|py| {
        err.value(py)
            .is_instance(&py.get_type::<pyo3::exceptions::PyException>())
    })? {
        return Err(err);
    }
    let classified = Python::attach(|py| -> PyResult<(&'static str, Py<PyAny>)> {
        persist_partial_attempt_to_history(
            py,
            held.bind(py).clone(),
            stream_result.bind(py).clone(),
        )?;
        let llm = py.import("protocore.contracts.llm")?;
        let value = err.value(py);
        for (name, tag) in [
            ("LLMContextWindowExceeded", "context_window"),
            ("LLMStreamIdleError", "idle"),
            ("LLMRateLimitError", "rate_limit"),
            ("LLMTimeoutError", "timeout"),
            ("LLMProviderError", "provider"),
        ] {
            if let Ok(class) = llm.getattr(name)
                && value.is_instance(&class)?
            {
                return Ok((tag, value.clone().into_any().unbind()));
            }
        }
        Ok(("crash", value.clone().into_any().unbind()))
    })?;
    let (tag, error) = classified;

    match tag {
        "context_window" => {
            let generator = Python::attach(|py| {
                handle_context_window_exceeded(py, held.bind(py).clone(), error.bind(py).clone())
            })?;
            forward_all(shared, generator).await?;
            if Python::attach(|py| held.bind(py).getattr("is_terminal")?.is_truthy())? {
                return Ok(StreamFailure::Terminal);
            }
            *current_context = rebuilt_context(shared, held).await?;
            Ok(StreamFailure::Restream)
        }
        "idle" => {
            // The stream went quiet. A model that stalls AFTER its last tool
            // result has its evidence in hand and only needs to be asked for
            // the answer, so this starts the wind-down rather than ending the
            // run. The failure is stashed first: if the wind-down produces
            // nothing, that is what the run reports instead of completing
            // silently with no answer.
            if let Some(envelopes) = enter_wind_down(held, CAUSE_PROVIDER_ERROR)? {
                *stored_stream_error = Some((error, "llm_stream_idle".to_string()));
                *max_messages = wind_down_budget(held, assistant_message_idx)?;
                for envelope in envelopes {
                    emit(shared, envelope).await?;
                }
                let persisting = Python::attach(|py| {
                    held.bind(py)
                        .call_method0("_persist_snapshot")
                        .map(Bound::unbind)
                })?;
                await_py(shared, persisting).await?;
                *current_context = rebuilt_context(shared, held).await?;
                return Ok(StreamFailure::WindDown);
            }
            // A transient stall on a forced continuation must not bury an
            // answer the reader already received: complete on it rather than
            // failing the run.
            if preserve_answer(shared, held).await? {
                return Ok(StreamFailure::Returned);
            }
            llm_terminal(shared, held, &error, "llm_stream_idle").await?;
            Ok(StreamFailure::Terminal)
        }
        "rate_limit" | "timeout" => {
            // A transient upstream failure. Both are classified retryable, so
            // they get the recovery a generic provider failure gets, plus a
            // bounded retry in place. The order is deliberate: a healthy
            // sibling endpoint beats sleeping on a sick one, because the
            // backoff is a bet that this endpoint recovers and the chain
            // exists for the runs where that bet is wrong.
            let kind = if tag == "rate_limit" {
                "llm_rate_limit"
            } else {
                "llm_timeout"
            };
            let advancing = Python::attach(|py| {
                advance_provider_chain(py, held.bind(py).clone(), error.bind(py).clone(), kind)
            })?;
            let advanced = await_py(shared, advancing).await?;
            if Python::attach(|py| advanced.bind(py).is_truthy())? {
                let envelope = Python::attach(|py| {
                    let engine = held.bind(py);
                    let state: String = engine.getattr("state")?.getattr("value")?.extract()?;
                    event(
                        py,
                        EventType::StateChanged,
                        &run_id_of(engine)?,
                        payload(vec![
                            ("from", Value::from(state.clone())),
                            ("to", Value::from(state)),
                            ("reason", Value::from("model_fallback_triggered")),
                            ("fallback_model_id", py_to_value(advanced.bind(py))?),
                            (
                                "primary_error",
                                Value::from(error.bind(py).str()?.extract::<String>()?),
                            ),
                            ("error_class", Value::from(kind)),
                        ]),
                    )
                })?;
                emit(shared, envelope).await?;
                *current_context = rebuilt_context(shared, held).await?;
                return Ok(StreamFailure::Restream);
            }
            // A bounded retry in place. The streak resets after any stream
            // that completes, so the bound is per run of consecutive failures.
            let retryable = Python::attach(|py| -> PyResult<bool> {
                let engine = held.bind(py);
                let attempts: i64 = engine.getattr("_transient_stream_retry_count")?.extract()?;
                Ok(attempts < rc_snapshot(engine)?.llm_transient_error_retry_max_attempts)
            })?;
            if retryable {
                let failed = Python::attach(|py| -> PyResult<Py<PyAny>> {
                    let engine = held.bind(py);
                    let usage = engine.getattr("total_usage")?;
                    let kwargs = PyDict::new(py);
                    kwargs.set_item("kind", "inference")?;
                    kwargs.set_item("input_tokens", usage.getattr("this_turn_input")?)?;
                    kwargs.set_item("output_tokens", usage.getattr("this_turn_output")?)?;
                    kwargs.set_item("success", false)?;
                    Ok(py
                        .import("protocore.runtime.correctness_bind")?
                        .call_method("commit_usage", (engine,), Some(&kwargs))?
                        .unbind())
                })?;
                if !Python::attach(|py| failed.bind(py).is_none()) {
                    emit(shared, failed).await?;
                }
                let (envelope, delay) = Python::attach(|py| -> PyResult<(Py<PyAny>, f64)> {
                    let engine = held.bind(py);
                    let attempts: i64 = engine
                        .getattr("_transient_stream_retry_count")?
                        .extract::<i64>()?
                        + 1;
                    engine.setattr("_transient_stream_retry_count", attempts)?;
                    let delay = transient_retry_backoff_seconds(
                        rc_of(engine)?,
                        attempts,
                        error.bind(py).clone(),
                    )?;
                    let state: String = engine.getattr("state")?.getattr("value")?.extract()?;
                    let envelope = event(
                        py,
                        EventType::StateChanged,
                        &run_id_of(engine)?,
                        payload(vec![
                            ("from", Value::from(state.clone())),
                            ("to", Value::from(state)),
                            ("reason", Value::from("transient_llm_error_retry")),
                            ("error_class", Value::from(kind)),
                            ("attempt", Value::from(attempts)),
                            ("backoff_seconds", Value::from(delay)),
                            (
                                "primary_error",
                                Value::from(error.bind(py).str()?.extract::<String>()?),
                            ),
                        ]),
                    )?;
                    Ok((envelope, delay))
                })?;
                emit(shared, envelope).await?;
                if delay > 0.0 {
                    let sleeping = Python::attach(|py| {
                        py.import("asyncio")?
                            .call_method1("sleep", (delay,))
                            .map(Bound::unbind)
                    })?;
                    await_py(shared, sleeping).await?;
                }
                *current_context = rebuilt_context(shared, held).await?;
                return Ok(StreamFailure::Restream);
            }
            // No sibling endpoint and no retries left. Even then, an answer
            // the reader already received is not buried.
            if preserve_answer(shared, held).await? {
                return Ok(StreamFailure::Returned);
            }
            llm_terminal(shared, held, &error, kind).await?;
            Ok(StreamFailure::Terminal)
        }
        "provider" => {
            // The adapters' catch-all: a refusal and an outage arrive here as
            // the same type, so only the classification attached to the error
            // decides whether another endpoint could serve it. An unclassified
            // one never advances.
            let advancing = Python::attach(|py| {
                advance_provider_chain(
                    py,
                    held.bind(py).clone(),
                    error.bind(py).clone(),
                    "llm_provider_error",
                )
            })?;
            let advanced = await_py(shared, advancing).await?;
            if Python::attach(|py| advanced.bind(py).is_truthy())? {
                let envelope = Python::attach(|py| {
                    let engine = held.bind(py);
                    let state: String = engine.getattr("state")?.getattr("value")?.extract()?;
                    event(
                        py,
                        EventType::StateChanged,
                        &run_id_of(engine)?,
                        payload(vec![
                            ("from", Value::from(state.clone())),
                            ("to", Value::from(state)),
                            ("reason", Value::from("model_fallback_triggered")),
                            ("fallback_model_id", py_to_value(advanced.bind(py))?),
                            (
                                "primary_error",
                                Value::from(error.bind(py).str()?.extract::<String>()?),
                            ),
                        ]),
                    )
                })?;
                emit(shared, envelope).await?;
                return Ok(StreamFailure::Restream);
            }
            // Nowhere else to go. Wind the run down rather than dropping it:
            // the partial the reader saw is in the transcript, the model has
            // whatever evidence it gathered, and one narrowed turn is enough to
            // turn that into an answer. The failure is stashed so a wind-down
            // that produces nothing still reports it.
            if let Some(envelopes) = enter_wind_down(held, CAUSE_PROVIDER_ERROR)? {
                *stored_stream_error = Some((error, "llm_provider_error".to_string()));
                *max_messages = wind_down_budget(held, assistant_message_idx)?;
                for envelope in envelopes {
                    emit(shared, envelope).await?;
                }
                let persisting = Python::attach(|py| {
                    held.bind(py)
                        .call_method0("_persist_snapshot")
                        .map(Bound::unbind)
                })?;
                await_py(shared, persisting).await?;
                *current_context = rebuilt_context(shared, held).await?;
                return Ok(StreamFailure::WindDown);
            }
            if preserve_answer(shared, held).await? {
                return Ok(StreamFailure::Returned);
            }
            llm_terminal(shared, held, &error, "llm_provider_error").await?;
            Ok(StreamFailure::Terminal)
        }
        _ => {
            // The catch-all must NOT start the wind-down. It catches real
            // crashes, not provider failures, and winding down would let a
            // later best-effort turn complete successfully and swallow the
            // crash. An unclassified failure stays terminal so the original
            // error is always surfaced.
            //
            // The traceback is recorded here as well as at the terminal. The
            // two answer different questions: this one names the turn the crash
            // landed on, and it is written even if driving the terminal then
            // raises in turn.
            Python::attach(|py| {
                let engine = held.bind(py);
                warn_with(
                    py,
                    &format!(
                        "DIAG query.stream_crashed run={} tenant={} turn={} assistant_message={assistant_message_idx} exception={} message={}",
                        run_id_of(engine)?,
                        cfg(engine)?.getattr("tenant_id")?.str()?,
                        turn_id_of(engine)?,
                        error.bind(py).get_type().name()?,
                        error.bind(py).str()?,
                    ),
                    error.bind(py),
                )
            })?;
            llm_terminal(shared, held, &error, INTERNAL_ERROR_KIND).await?;
            Ok(StreamFailure::Terminal)
        }
    }
}

/// Complete on an answer the reader already has, if there is one.
async fn preserve_answer(shared: &Shared, held: &Py<PyAny>) -> PyResult<bool> {
    if !Python::attach(|py| preserve_completed_answer_on_stream_error(held.bind(py).clone()))? {
        return Ok(false);
    }
    let generator = Python::attach(|py| {
        complete_run_on_preserved_answer(
            py,
            held.bind(py).clone(),
            "stream_error_completed_answer_preserved",
        )
    })?;
    forward_all(shared, generator).await?;
    Ok(true)
}
/// What a truncated stream left the loop to do.
enum Truncation {
    /// Nothing was truncated.
    None,
    Restream,
    WindDown,
    Terminal,
    Returned,
}

/// Recover a stream the output cap cut short.
///
/// Two shapes reach here. In the first the model started a call and ran out of
/// output before it closed the arguments; dispatching that partial would
/// silently corrupt whatever the call was aimed at, so the recovered bytes are
/// landed as a clean write where that is possible and the rest is answered
/// with a chunking instruction. In the second the model was cut off mid-prose
/// with no call at all, which is answered by asking it to resume.
///
/// A stream that ended with no finish delta is folded into the second shape: a
/// finish-less, call-less stream is an incomplete turn, and treating it as a
/// normal completion sealed a mid-sentence fragment as the run's final answer.
/// A stop that broke the stream leaves the same signature and is deliberately
/// excluded — an interrupted turn is not recovered, it is cancelled.
#[allow(clippy::too_many_arguments)]
async fn recover_truncation(
    shared: &Shared,
    held: &Py<PyAny>,
    stream_result: &Py<PyAny>,
    assistant_message_idx: i64,
    max_messages: &mut i64,
    current_context: &mut Py<PyAny>,
) -> PyResult<Truncation> {
    let truncated: Vec<Py<PyAny>> = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
        let mut out: Vec<Py<PyAny>> = Vec::new();
        for call in stream_result.bind(py).getattr("tool_calls")?.try_iter()? {
            let call = call?;
            if call.getattr("truncated_by_output_cap")?.is_truthy()? {
                out.push(call.unbind());
            }
        }
        Ok(out)
    })?;

    if !truncated.is_empty() {
        Python::attach(|py| {
            persist_partial_attempt_to_history(
                py,
                held.bind(py).clone(),
                stream_result.bind(py).clone(),
            )
        })?;
        let within_budget = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            let spent: i64 = engine.getattr("_max_output_recovery_count")?.extract()?;
            let rounds = rc_snapshot(engine)?.max_output_recovery_rounds;
            if spent >= rounds {
                return Ok(false);
            }
            engine.setattr("_max_output_recovery_count", spent + 1)?;
            Ok(true)
        })?;
        if within_budget {
            return recover_truncated_calls(
                shared,
                held,
                stream_result,
                &truncated,
                current_context,
            )
            .await;
        }
        // The model packed an oversized call and ran out of budget on every
        // round. Wind down so it is asked for a compact answer on a surface
        // that has nothing else on it. The recovery counter is pinned to its
        // spent value, or the per-message reset would hand the wind-down turns
        // a fresh budget and let them re-enter this recovery; left spent, a
        // re-truncation during the wind-down reaches here again, where the
        // wind-down is already armed and the terminal below takes over with the
        // original reason.
        if let Some(envelopes) = enter_wind_down(held, CAUSE_OUTPUT_TOKEN_BUDGET)? {
            *max_messages = wind_down_budget(held, assistant_message_idx)?;
            Python::attach(|py| {
                held.bind(py)
                    .setattr("_terminal_backstop_turn_active", true)
            })?;
            for envelope in envelopes {
                emit(shared, envelope).await?;
            }
            let persisting = Python::attach(|py| {
                held.bind(py)
                    .call_method0("_persist_snapshot")
                    .map(Bound::unbind)
            })?;
            await_py(shared, persisting).await?;
            *current_context = rebuilt_context(shared, held).await?;
            return Ok(Truncation::WindDown);
        }
        let error = Python::attach(|py| {
            runtime_error(
                py,
                "MaxOutputTokensExhausted",
                "max_output_recovery_rounds exhausted (mid-tool-call truncation)",
            )
        })?;
        llm_terminal(shared, held, &error, "output_length_exhausted").await?;
        return Ok(Truncation::Terminal);
    }

    let cut_short = Python::attach(|py| -> PyResult<bool> {
        let engine = held.bind(py);
        let result = stream_result.bind(py);
        let reason: Option<String> = result.getattr("finish_reason")?.extract()?;
        Ok(matches!(reason.as_deref(), Some("length") | None)
            && !result.getattr("tool_calls")?.is_truthy()?
            && !engine.getattr("stop_requested")?.is_truthy()?)
    })?;
    if !cut_short {
        return Ok(Truncation::None);
    }
    Python::attach(|py| {
        persist_partial_attempt_to_history(
            py,
            held.bind(py).clone(),
            stream_result.bind(py).clone(),
        )
    })?;
    let within_budget = Python::attach(|py| -> PyResult<bool> {
        let engine = held.bind(py);
        let spent: i64 = engine.getattr("_max_output_recovery_count")?.extract()?;
        if spent >= rc_snapshot(engine)?.max_output_recovery_rounds {
            return Ok(false);
        }
        engine.setattr("_max_output_recovery_count", spent + 1)?;
        Ok(true)
    })?;
    if within_budget {
        let envelope = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let engine = held.bind(py);
            append_synthetic_turn(
                py,
                engine,
                MessageRole::User,
                "Resume directly from where you left off, without preamble or repetition.",
                SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE,
            )?;
            let round: i64 = engine.getattr("_max_output_recovery_count")?.extract()?;
            let state: String = engine.getattr("state")?.getattr("value")?.extract()?;
            event(
                py,
                EventType::StateChanged,
                &run_id_of(engine)?,
                payload(vec![
                    ("from", Value::from(state.clone())),
                    ("to", Value::from(state)),
                    ("reason", Value::from("max_output_token_recovery")),
                    ("round", Value::from(round)),
                ]),
            )
        })?;
        emit(shared, envelope).await?;
        *current_context = rebuilt_context(shared, held).await?;
        return Ok(Truncation::Restream);
    }
    if let Some(envelopes) = enter_wind_down(held, CAUSE_OUTPUT_TOKEN_BUDGET)? {
        *max_messages = wind_down_budget(held, assistant_message_idx)?;
        Python::attach(|py| {
            held.bind(py)
                .setattr("_terminal_backstop_turn_active", true)
        })?;
        for envelope in envelopes {
            emit(shared, envelope).await?;
        }
        let persisting = Python::attach(|py| {
            held.bind(py)
                .call_method0("_persist_snapshot")
                .map(Bound::unbind)
        })?;
        await_py(shared, persisting).await?;
        *current_context = rebuilt_context(shared, held).await?;
        return Ok(Truncation::WindDown);
    }
    let error = Python::attach(|py| {
        runtime_error(
            py,
            "MaxOutputTokensExhausted",
            "max_output_recovery_rounds exhausted",
        )
    })?;
    llm_terminal(shared, held, &error, "output_length_exhausted").await?;
    Ok(Truncation::Terminal)
}

/// Land what a truncated write produced, and ask for the rest in chunks.
async fn recover_truncated_calls(
    shared: &Shared,
    held: &Py<PyAny>,
    stream_result: &Py<PyAny>,
    truncated: &[Py<PyAny>],
    current_context: &mut Py<PyAny>,
) -> PyResult<Truncation> {
    // A call qualifies for salvage only when the driver is on, the tool is a
    // BUILT-IN chunkable write — the salvage dispatches one, so a flagged
    // tenant tool keeps its own recovery rather than being silently rewritten
    // — a real target path resolves, and a non-empty partial body was
    // recovered. Everything else keeps the chunking protocol and is never
    // dispatched.
    let salvage_jobs: Vec<(Py<PyAny>, String)> =
        Python::attach(|py| -> PyResult<Vec<(Py<PyAny>, String)>> {
            let engine = held.bind(py);
            let mut jobs: Vec<(Py<PyAny>, String)> = Vec::new();
            if !py
                .import("protocore.runtime.longfile_convergence")?
                .call_method1("is_enabled", (engine,))?
                .is_truthy()?
            {
                return Ok(jobs);
            }
            for call in truncated {
                let call = call.bind(py);
                let name: String = call.getattr("name")?.extract()?;
                if !CHUNKABLE_CONTENT_MUTATION_ALLOWLIST.contains(&name.as_str()) {
                    continue;
                }
                if truncated_call_state_path_py(call.clone())?.is_none() {
                    continue;
                }
                let salvaged = salvage_truncated_content_py(call.clone())?;
                if !salvaged.is_empty() {
                    jobs.push((call.clone().unbind(), salvaged));
                }
            }
            Ok(jobs)
        })?;
    let salvaged_ids: Vec<String> = Python::attach(|py| -> PyResult<Vec<String>> {
        salvage_jobs
            .iter()
            .map(|(call, _)| call.bind(py).getattr("id")?.extract())
            .collect()
    })?;
    let truncated_ids: Vec<String> = Python::attach(|py| -> PyResult<Vec<String>> {
        truncated
            .iter()
            .map(|call| call.bind(py).getattr("id")?.extract())
            .collect()
    })?;

    // Dispatch the complete siblings so work the model legitimately finished
    // alongside the truncated one is not lost. The cap ends the stream, so
    // every complete call precedes the truncated tail and dispatching them here
    // keeps causal order. Without this their calls stay unanswered and the wire
    // repair fills opaque placeholders in on every later request: finished work
    // dropped, and the model reading failures that never happened.
    let siblings: Vec<Py<PyAny>> = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
        let mut out: Vec<Py<PyAny>> = Vec::new();
        for call in stream_result.bind(py).getattr("tool_calls")?.try_iter()? {
            let call = call?;
            let call_id: String = call.getattr("id")?.extract()?;
            if !truncated_ids.contains(&call_id) {
                out.push(call.unbind());
            }
        }
        Ok(out)
    })?;
    for call in &siblings {
        // The stop is re-read before EACH dispatch: this is a distinct entry
        // point that runs after several await boundaries where a stop can land.
        if stop_requested(held)? {
            cancel_teardown(shared, held).await?;
            return Ok(Truncation::Returned);
        }
        if forward_one_dispatch(shared, held, call).await? {
            return Ok(Truncation::Returned);
        }
        let call_id: String = Python::attach(|py| call.bind(py).getattr("id")?.extract())?;
        if result_is_terminal(held, &call_id)? {
            // A sibling ended the run. Pair the unanswered calls — the
            // unsalvaged truncated ones and any sibling never reached — and
            // close: the truncated tail is moot once the model has finished.
            pair_dangling(held)?;
            finish_voluntarily(shared, held).await?;
            return Ok(Truncation::Returned);
        }
    }

    // Land each salvageable partial as a clean write. The salvage is dispatched
    // as already approved — it is the runtime recovering the model's OWN
    // content, not a new approval surface — so the pending branch below is
    // defensive and is never reached while that holds.
    for (call, salvaged) in &salvage_jobs {
        if stop_requested(held)? {
            cancel_teardown(shared, held).await?;
            return Ok(Truncation::Returned);
        }
        let generator = Python::attach(|py| {
            salvage_truncated_write_to_disk(
                py,
                held.bind(py).clone(),
                call.bind(py).clone(),
                salvaged.clone(),
            )
        })?;
        let iterator = Python::attach(|py| aiter_of(generator.bind(py)));
        let mut pending = false;
        while let Some(item) = next_item(shared, &iterator).await? {
            let waiting = Python::attach(|py| -> PyResult<Option<String>> {
                let item = item.bind(py);
                if event_name(&item)? != "tool_call_pending" {
                    return Ok(None);
                }
                let call_id = item
                    .getattr("payload")?
                    .call_method1("get", ("tool_call_id", ""))?
                    .str()?
                    .extract()?;
                Ok(Some(call_id))
            })?;
            if let Some(call_id) = waiting {
                hold_for_approval(shared, held, &call_id).await?;
                pending = true;
            }
            emit(shared, item).await?;
        }
        if pending {
            return Ok(Truncation::Returned);
        }
    }

    if !salvage_jobs.is_empty() {
        // The original truncated calls are never dispatched. Pairing them with
        // the interrupted result keeps the provider's own attempt valid on a
        // reload, while the clean synthetic pair records the write that
        // actually reached disk.
        pair_dangling(held)?;
    }

    // The rest keep the chunking protocol. The instruction names the path and
    // the per-call budget, and on a repeat truncation of a path with no body at
    // all it LOWERS that budget, so the retry writes a smaller first chunk that
    // fits under the cap, lands bytes, and lets the driver engage next round.
    let announced = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = held.bind(py);
        let unsalvaged = PyList::empty(py);
        for call in truncated {
            let call = call.bind(py);
            let call_id: String = call.getattr("id")?.extract()?;
            if !salvaged_ids.contains(&call_id) {
                unsalvaged.append(call)?;
            }
        }
        let mut resume_text = String::new();
        if !unsalvaged.is_empty() {
            resume_text = build_truncation_chunk_recovery_text(
                py,
                engine.clone(),
                unsalvaged.clone().into_any(),
            )?;
            // A chunkable write cut before any body left nothing to salvage
            // but IS a large file in progress: latch its real path so once the
            // smaller retry lands bytes the driver engages.
            let longfile = py.import("protocore.runtime.longfile_convergence")?;
            for call in unsalvaged.iter() {
                if is_content_mutation_truncation(py, engine.clone(), call.clone())? {
                    let path = truncated_call_state_path_py(call.clone())?;
                    longfile.call_method1("note_truncated_mutation", (engine, path))?;
                }
            }
        }
        // A recovery turn with no salvage added NO bytes and restarts the loop
        // without reaching the turn-end seam, so the stall clock advances here.
        // When a salvage did land bytes the clock was already reset, so this is
        // a correct no-op for that turn.
        py.import("protocore.runtime.longfile_convergence")?
            .call_method1("register_completed_turn", (engine,))?;
        if !resume_text.is_empty() {
            append_synthetic_turn(
                py,
                engine,
                MessageRole::User,
                &resume_text,
                SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE,
            )?;
        }
        let state: String = engine.getattr("state")?.getattr("value")?.extract()?;
        let round: i64 = engine.getattr("_max_output_recovery_count")?.extract()?;
        let names = PyList::empty(py);
        let all = PyList::empty(py);
        for call in truncated {
            let call = call.bind(py);
            names.append(call.getattr("name")?)?;
            all.append(call)?;
        }
        let mut fields = vec![
            ("from", Value::from(state.clone())),
            ("to", Value::from(state)),
            ("reason", Value::from("tool_call_truncation_recovery")),
            ("round", Value::from(round)),
            ("tools", py_to_value(&names)?),
            (
                "paths",
                py_to_value(truncated_call_paths_py(py, all.into_any())?.bind(py))?,
            ),
        ];
        // The key is present only when a salvage actually fired, so a disabled
        // driver's envelope is unchanged rather than carrying an empty list.
        if !salvage_jobs.is_empty() {
            let salvaged = PyList::empty(py);
            for (call, _) in &salvage_jobs {
                salvaged.append(call.bind(py))?;
            }
            fields.push((
                "salvaged_paths",
                py_to_value(truncated_call_paths_py(py, salvaged.into_any())?.bind(py))?,
            ));
        }
        event(
            py,
            EventType::StateChanged,
            &run_id_of(engine)?,
            payload(fields),
        )
    })?;
    emit(shared, announced).await?;
    *current_context = rebuilt_context(shared, held).await?;
    Ok(Truncation::Restream)
}
/// What an empty assistant turn left the loop to do.
enum EmptyTurn {
    None,
    Restream,
    Returned,
}

/// Answer an assistant turn that produced nothing consumable.
///
/// Two shapes, and they need different answers. A turn with reasoning but no
/// text and no calls burnt its whole output budget on thinking; it is answered
/// by keeping that reasoning and asking the model to continue. A turn with
/// nothing at all right after tools ran is a provider that treats the result as
/// the last word; it is answered by an assistant-then-user pair, so the wire
/// sequence stays valid, and one more stream.
#[allow(clippy::too_many_arguments)]
async fn recover_empty_turn(
    shared: &Shared,
    held: &Py<PyAny>,
    stream_result: &Py<PyAny>,
    text_buffer: &str,
    reasoning_buffer: &str,
    no_calls: bool,
    after_tools: bool,
    assistant_message_idx: i64,
    max_messages: &mut i64,
    current_context: &mut Py<PyAny>,
) -> PyResult<EmptyTurn> {
    let empty_budget = Python::attach(|py| -> PyResult<i64> {
        Ok(rc_snapshot(held.bind(py))?.max_consecutive_empty_responses)
    })?;
    if text_buffer.is_empty() && no_calls && !reasoning_buffer.is_empty() && empty_budget > 0 {
        let within = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            let spent: i64 = engine
                .getattr("_consecutive_empty_responses")?
                .extract::<i64>()?
                + 1;
            engine.setattr("_consecutive_empty_responses", spent)?;
            persist_partial_attempt_to_history(py, engine.clone(), stream_result.bind(py).clone())?;
            Ok(spent <= empty_budget)
        })?;
        if within {
            // The empty turn keeps its reasoning so the next call can re-send
            // it — some providers require that — with no visible blocks, which
            // keeps the wire shape intact. Then the continue.
            let envelope = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let engine = held.bind(py);
                let rc = rc_snapshot(engine)?;
                append_synthetic_turn(
                    py,
                    engine,
                    MessageRole::User,
                    &rc.continue_prompt_text,
                    SYNTHETIC_RECOVERY_THINKING_CONTINUE,
                )?;
                let round: i64 = engine.getattr("_consecutive_empty_responses")?.extract()?;
                let state: String = engine.getattr("state")?.getattr("value")?.extract()?;
                event(
                    py,
                    EventType::StateChanged,
                    &run_id_of(engine)?,
                    payload(vec![
                        ("from", Value::from(state.clone())),
                        ("to", Value::from(state)),
                        ("reason", Value::from("continue_prompt_injected")),
                        ("round", Value::from(round)),
                        (
                            "reasoning_content_chars",
                            Value::from(reasoning_buffer.chars().count() as i64),
                        ),
                    ]),
                )
            })?;
            emit(shared, envelope).await?;
            *current_context = rebuilt_context(shared, held).await?;
            return Ok(EmptyTurn::Restream);
        }
        // The model burnt its budget on thinking round after round. Wind down
        // so it is asked for the best answer its evidence supports rather than
        // producing none at all. The counter is not reset by the per-message
        // reset, so it stays spent: another empty turn during the wind-down
        // reaches here again, where the wind-down is armed and the terminal
        // below takes over with the original reason.
        if wind_down(
            shared,
            held,
            CAUSE_PROVIDER_ERROR,
            assistant_message_idx,
            max_messages,
            current_context,
        )
        .await?
        {
            return Ok(EmptyTurn::Restream);
        }
        let error = Python::attach(|py| {
            runtime_error(
                py,
                "LLMProviderError",
                "consecutive empty responses with reasoning_content exceeded rc.max_consecutive_empty_responses",
            )
        })?;
        llm_terminal(shared, held, &error, "thinking_eats_all_tokens").await?;
        return Ok(EmptyTurn::Returned);
    }

    // Recovery succeeded, or never engaged — a later turn that hits the trap
    // gets a fresh budget.
    Python::attach(|py| held.bind(py).setattr("_consecutive_empty_responses", 0_i64))?;

    let post_tool = Python::attach(|py| -> PyResult<bool> {
        let rc = rc_snapshot(held.bind(py))?;
        Ok(rc.resilience_post_tool_empty_nudge_enabled
            && text_buffer.is_empty()
            && no_calls
            && reasoning_buffer.is_empty()
            && after_tools
            && rc.max_consecutive_empty_responses > 0)
    })?;
    if post_tool {
        let within = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            let spent: i64 = engine
                .getattr("_post_tool_empty_nudge_count")?
                .extract::<i64>()?
                + 1;
            engine.setattr("_post_tool_empty_nudge_count", spent)?;
            Ok(spent <= empty_budget)
        })?;
        if within {
            // The pair keeps the sequence assistant-then-user rather than a
            // result followed straight by a user turn, which the wire refuses.
            // The assistant half carries the scaffold mark so its placeholder
            // is never mistaken for something the model actually answered.
            let envelope = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let engine = held.bind(py);
                let rc = rc_snapshot(engine)?;
                append_synthetic_turn(
                    py,
                    engine,
                    MessageRole::Assistant,
                    &rc.post_tool_empty_nudge_assistant_text,
                    SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE,
                )?;
                append_synthetic_turn(
                    py,
                    engine,
                    MessageRole::User,
                    &rc.post_tool_empty_nudge_user_text,
                    SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE,
                )?;
                same_state_change(py, engine, "post_tool_empty_nudge")
            })?;
            emit(shared, envelope).await?;
            *current_context = rebuilt_context(shared, held).await?;
            return Ok(EmptyTurn::Restream);
        }
        // Spent — fall through to the ordinary no-tool completion, which has
        // its own nudge and its own terminal. The latch stays where it is, so
        // this cannot loop.
    }

    // A turn that produced anything clears the counter, so a one-off empty
    // early in the run does not spend the budget for the rest of it.
    if !text_buffer.is_empty() || !no_calls || !reasoning_buffer.is_empty() {
        Python::attach(|py| held.bind(py).setattr("_post_tool_empty_nudge_count", 0_i64))?;
    }
    Ok(EmptyTurn::None)
}

/// What a call with unfinished arguments left the loop to do.
enum PartialArgs {
    None,
    Restream,
    Returned,
}

/// Answer a call whose arguments were cut off before they closed.
///
/// The model opened a call and the stream ended before the arguments did; the
/// parser balanced the braces to get something parseable and flagged it. The
/// output-cap branch only covers a stream the provider itself said ran long;
/// this is the shape where the model simply stops. Dispatching what is left
/// makes the tool fail on validation and teaches the model nothing, so instead
/// each such call gets a failed result carrying an instruction to chunk, the
/// siblings that were fine still run, and the turn is re-driven.
async fn recover_partial_arguments(
    shared: &Shared,
    held: &Py<PyAny>,
    stream_result: &Py<PyAny>,
    pending_tool_calls: &[Py<PyAny>],
    previous_tool_results_ready_at: &mut Option<f64>,
    current_context: &mut Py<PyAny>,
) -> PyResult<PartialArgs> {
    let truncated: Vec<Py<PyAny>> = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
        let result = stream_result.bind(py);
        let reason: Option<String> = result.getattr("finish_reason")?.extract()?;
        if reason.as_deref() != Some("stop") {
            return Ok(Vec::new());
        }
        let mut out: Vec<Py<PyAny>> = Vec::new();
        for call in pending_tool_calls {
            let call = call.bind(py);
            if call.getattr("args_partial_truncated")?.is_truthy()?
                && !call.getattr("truncated_by_output_cap")?.is_truthy()?
            {
                out.push(call.clone().unbind());
            }
        }
        Ok(out)
    })?;
    if truncated.is_empty() {
        return Ok(PartialArgs::None);
    }
    // A model stuck emitting an opening brace and stopping would otherwise
    // consume the whole turn budget.
    let spent = Python::attach(|py| -> PyResult<bool> {
        let engine = held.bind(py);
        let spent: i64 = engine
            .getattr("_tool_call_truncated_recovery_count")?
            .extract()?;
        Ok(spent >= rc_snapshot(engine)?.tool_call_max_truncation_recoveries_per_message)
    })?;
    if spent {
        let error = Python::attach(|py| {
            runtime_error(
                py,
                "LLMProviderError",
                "tool_call_max_truncation_recoveries_per_message exhausted (model kept emitting partial tool args + stop)",
            )
        })?;
        llm_terminal(shared, held, &error, "tool_call_truncated_exhausted").await?;
        return Ok(PartialArgs::Returned);
    }
    let envelopes = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
        let engine = held.bind(py);
        let round: i64 = engine
            .getattr("_tool_call_truncated_recovery_count")?
            .extract::<i64>()?
            + 1;
        engine.setattr("_tool_call_truncated_recovery_count", round)?;
        let rc = rc_snapshot(engine)?;
        let chunk_bytes = rc.tool_call_max_input_chunk_bytes;
        // A rough lines-per-chunk proxy — around fifty characters a line works
        // for both source and prose. The lower bound keeps the message
        // intelligible for a very small override. The chunk count gives the
        // model a concrete ceiling so it can plan several turns, and its floor
        // of two guarantees it is always told to expect more than one —
        // otherwise a large override renders as "one chunk", which contradicts
        // the instruction not to simply retry.
        let chunk_bytes_lines = 1.max(chunk_bytes / 50);
        let chunk_count_estimate = 2.max((10240 / chunk_bytes.max(1)) + 1);
        let dumped = PyDict::new(py);
        dumped.set_item("ensure_ascii", false)?;
        let json = py.import("json")?;
        let mut out: Vec<Py<PyAny>> = Vec::new();
        for call in &truncated {
            let call = call.bind(py);
            let name: String = call.getattr("name")?.extract()?;
            let call_id: String = call.getattr("id")?.extract()?;
            let rendered: String = json
                .call_method("dumps", (call.getattr("arguments")?,), Some(&dumped))?
                .extract()?;
            let partial_length = rendered.chars().count() as i64;
            warn(
                py,
                &format!(
                    "DIAG tool_dispatch.tool_call_truncated tool_name={name} partial_length={partial_length} finish_reason=stop round={round}"
                ),
            )?;
            // Both halves go out together, so the instruction reads in the
            // language the model is working in whichever that is.
            let fill = |template: &str| -> PyResult<String> {
                let kwargs = PyDict::new(py);
                kwargs.set_item("tool_name", &name)?;
                kwargs.set_item("partial_length", partial_length)?;
                kwargs.set_item("chunk_bytes", chunk_bytes)?;
                kwargs.set_item("chunk_bytes_lines", chunk_bytes_lines)?;
                kwargs.set_item("chunk_count_estimate", chunk_count_estimate)?;
                PyString::new(py, template)
                    .call_method("format", (), Some(&kwargs))?
                    .extract()
            };
            let message = format!(
                "{}\n\n{}",
                fill(&rc.tool_call_truncation_recovery_message_en)?,
                fill(&rc.tool_call_truncation_recovery_message_ru)?
            );
            let mut error = Map::new();
            error.insert("kind".to_string(), Value::from("tool_call_truncated"));
            error.insert("message".to_string(), Value::from(message.clone()));
            let mut block = Map::new();
            block.insert("type".to_string(), Value::from("text"));
            block.insert("text".to_string(), Value::from(message.clone()));
            out.push(event(
                py,
                EventType::ToolResult,
                &run_id_of(engine)?,
                payload(vec![
                    ("tool_call_id", Value::from(call_id.clone())),
                    ("success", Value::Bool(false)),
                    ("error", Value::Object(error)),
                    ("content_blocks", Value::Array(vec![Value::Object(block)])),
                ]),
            )?);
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
            engine.call_method1("forget_tool_name", (&call_id,))?;
        }
        Ok(out)
    })?;
    for envelope in envelopes {
        emit(shared, envelope).await?;
    }
    let persisting = Python::attach(|py| {
        held.bind(py)
            .call_method0("_persist_snapshot")
            .map(Bound::unbind)
    })?;
    await_py(shared, persisting).await?;

    // The siblings that were fine still run, so work the model legitimately
    // finished alongside the truncated call is not lost.
    let truncated_ids: Vec<String> = Python::attach(|py| -> PyResult<Vec<String>> {
        truncated
            .iter()
            .map(|call| call.bind(py).getattr("id")?.extract())
            .collect()
    })?;
    for call in pending_tool_calls {
        let call_id: String = Python::attach(|py| call.bind(py).getattr("id")?.extract())?;
        if truncated_ids.contains(&call_id) {
            continue;
        }
        if stop_requested(held)? {
            cancel_teardown(shared, held).await?;
            return Ok(PartialArgs::Returned);
        }
        if forward_one_dispatch(shared, held, call).await? {
            return Ok(PartialArgs::Returned);
        }
        if result_is_terminal(held, &call_id)? {
            pair_dangling(held)?;
            finish_voluntarily(shared, held).await?;
            return Ok(PartialArgs::Returned);
        }
    }
    // The stop envelope goes out AFTER every dispatch, so a reader's window on
    // this assistant message closes only once all of its results are on the
    // wire. The token figures cover this one attempt.
    *previous_tool_results_ready_at = Some(Python::attach(|py| -> PyResult<f64> {
        py.import("time")?.call_method0("perf_counter")?.extract()
    })?);
    let stop = Python::attach(|py| {
        let engine = held.bind(py);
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
    emit(shared, stop).await?;
    *current_context = rebuilt_context(shared, held).await?;
    Ok(PartialArgs::Restream)
}
/// What a turn that asked for no tools left the loop to do.
enum NoTools {
    Restream,
    Returned,
}

/// Close, nudge or repair a turn the model ended without calling anything.
#[allow(clippy::too_many_arguments)]
async fn finish_without_tools(
    shared: &Shared,
    held: &Py<PyAny>,
    text_buffer: &str,
    reasoning_buffer: &str,
    stored_stream_error: &Option<(Py<PyAny>, String)>,
    terminal_nudge_used: &mut bool,
    assistant_message_idx: i64,
    max_messages: &mut i64,
    current_context: &mut Py<PyAny>,
) -> PyResult<NoTools> {
    // A stop that landed while this stream was opening breaks it immediately
    // and leaves an empty result. Without this the empty turn falls through to
    // the success completion below and an aborted turn is scored as a clean
    // answer. This runs BEFORE the terminal nudge, so a cancelled run is never
    // nudged into one more turn.
    if stop_requested(held)? {
        let closing = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
            let engine = held.bind(py);
            let from_state = engine.getattr("state")?;
            let cancelled = loop_state(py, "CANCELLED")?;
            let change = emit_state_change(
                py,
                engine.clone(),
                from_state,
                cancelled.bind(py).clone(),
                "stop_requested",
            )?;
            engine.call_method1("transition_to", (cancelled,))?;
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
        emit(shared, closing.0).await?;
        emit(shared, closing.1).await?;
        return Ok(NoTools::Returned);
    }

    // The model ended with prose and no call while a large file is in flight —
    // the "write one header, then idle" shape. Advance the stall clock and, on
    // a stall, force the next tool and drive one more turn rather than
    // completing an incomplete file. This runs BEFORE the nudge and the
    // completion, so a stalled run converges first.
    if drive_convergence(shared, held).await? {
        *max_messages = (*max_messages).max(assistant_message_idx + 1);
        *current_context = rebuilt_context(shared, held).await?;
        return Ok(NoTools::Restream);
    }

    // The nudge always fires here, because a prose-only "done, I created the
    // file" with no calls at all must still be turned into the actual write.
    // The redundant narration the nudge can manufacture is suppressed at the
    // stream instead — text only, never the calls — so the nudged turn still
    // writes the file and seals it while its commentary reaches nobody.
    if Python::attach(|py| terminal_tool_nudge_required(held.bind(py).clone()))?
        && !*terminal_nudge_used
    {
        *terminal_nudge_used = true;
        *max_messages = (*max_messages).max(assistant_message_idx + 1);
        Python::attach(|py| append_terminal_tool_nudge(py, held.bind(py).clone()))?;
        *current_context = rebuilt_context(shared, held).await?;
        let envelope =
            Python::attach(|py| same_state_change(py, held.bind(py), "terminal_tool_nudge"))?;
        emit(shared, envelope).await?;
        return Ok(NoTools::Restream);
    }

    // If a typed stream failure started a wind-down and the run still has no
    // answer, that failure is the outcome rather than a silent completion. Only
    // if the wind-down produced nothing, though — one that got the model to
    // write its answer did its job.
    if let Some((error, kind)) = stored_stream_error
        && !run_is_answered(held)?
    {
        llm_terminal(shared, held, error, kind).await?;
        return Ok(NoTools::Returned);
    }

    // The substantive-answer floor on the plain-stop path. The model stopped
    // without calling anything, so the gate at the dispatch seam never sees
    // this run — and a run that delegated, produced files and then said almost
    // nothing about them completes here, silently, as a success. The same floor
    // applies at this completion: when the work produced nothing a reader can
    // actually read, one bounded repair turn and re-drive. An answer that is
    // merely too short shares the gate's durable latch, so that test fires at
    // most once per run across both paths; an answer that is only a pointer to
    // a file the reader cannot open draws on its own budget, because one repair
    // turn was measured to detect that failure without fixing it.
    //
    // It never competes with the empty-completion guard below: that guard owns
    // the turn with no visible answer at all, and this requires one, so the two
    // are exact complements.
    if Python::attach(|py| plain_stop_answer_floor_applies(py, held.bind(py).clone()))? {
        let repaired = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
            let engine = held.bind(py);
            let rc = rc_snapshot(engine)?;
            // An empty repair text would inject an empty turn — complete as
            // before, with the latch unspent and nothing charged, which is what
            // "the gate did not fire" means on the terminal path too.
            if rc.finalize_prose_gate_repair_text.is_empty() {
                return Ok(None);
            }
            // The evidence is read BEFORE anything is appended: the measurement
            // is taken over the answer window, and the repair turn is part of
            // the transcript the moment it lands.
            let pointer = pointer_answer_evidence(py, engine.clone())?;
            let pointer = pointer.bind(py);
            // Which test fired decides which bound pays for the turn: the
            // short-answer floor spends its single shot, the pointer refusal
            // one attempt of its own. Keeping them apart is what lets the
            // pointer test ask more than once without handing the floor a
            // second veto it was never measured to need.
            let attempt = if pointer.is_none() {
                engine.setattr("_finalize_prose_gate_used", true)?;
                0
            } else {
                charge_pointer_answer_repair(engine.clone())?
            };
            append_answer_floor_repair_turn(py, engine.clone())?;
            let recorded = PyDict::new(py);
            recorded.set_item("attempt", attempt)?;
            recorded.set_item("pointer", pointer)?;
            recorded.set_item("persisting", engine.call_method0("_persist_snapshot")?)?;
            Ok(Some(recorded.into_any().unbind()))
        })?;
        if let Some(recorded) = repaired {
            *max_messages = (*max_messages).max(assistant_message_idx + 1);
            let persisting = Python::attach(|py| -> PyResult<Py<PyAny>> {
                Ok(recorded.bind(py).get_item("persisting")?.unbind())
            })?;
            // Persisted at once after the latch and the injection, so a crash
            // in the gap cannot lose the latch and repair twice, nor lose the
            // correction.
            await_py(shared, persisting).await?;
            *current_context = rebuilt_context(shared, held).await?;
            let envelope = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let engine = held.bind(py);
                let recorded = recorded.bind(py);
                let pointer = recorded.get_item("pointer")?;
                let rc = rc_snapshot(engine)?;
                // Two ways to get here, needing opposite readings. The floor
                // line says the answer was too short and repeats the threshold
                // it was measured against; the pointer line says the answer was
                // long enough and still delivered nothing, and carries the two
                // sizes that make that case. When both hold, the pointer line
                // is the one that explains the run.
                if pointer.is_none() {
                    warn(
                        py,
                        &format!(
                            "DIAG query.finalize_prose_gate.plain_stop_repair run={} tenant={} turn={} floor={}",
                            run_id_of(engine)?,
                            cfg(engine)?.getattr("tenant_id")?.str()?,
                            turn_id_of(engine)?,
                            rc.finalize_prose_gate_min_chars,
                        ),
                    )?;
                } else {
                    let attempt: i64 = recorded.get_item("attempt")?.extract()?;
                    let path: String = pointer.get_item(0)?.extract()?;
                    let answer_chars: i64 = pointer.get_item(1)?.extract()?;
                    let written_chars: i64 = pointer.get_item(2)?.extract()?;
                    warn(
                        py,
                        &format!(
                            "DIAG query.finalize_prose_gate.pointer_answer_repair run={} tenant={} turn={} attempt={attempt}/{} answer_chars={answer_chars} written_chars={written_chars} max_fraction={:.3} path={path}",
                            run_id_of(engine)?,
                            cfg(engine)?.getattr("tenant_id")?.str()?,
                            turn_id_of(engine)?,
                            rc.finalize_prose_gate_pointer_max_repair_attempts,
                            rc.finalize_prose_gate_pointer_max_answer_fraction,
                        ),
                    )?;
                }
                same_state_change(py, engine, "finalize_prose_gate_plain_stop_repair")
            })?;
            emit(shared, envelope).await?;
            return Ok(NoTools::Restream);
        }
    }

    // Reached only when the floor did NOT take this completion. If the pointer
    // refusal spent its whole budget and the answer is STILL a filing notice,
    // this is where the run gives up and hands the reader that notice — the one
    // outcome the mechanism exists to make visible, and invisible everywhere
    // else, because a run that finishes on a repaired answer looks identical
    // from here on.
    Python::attach(|py| release_pointer_answer_repair(py, held.bind(py).clone()))?;

    // The model is completing voluntarily on prose. A truncation-gated file may
    // be complete enough and still unsealed — the stall driver above stays
    // silent for a run that kept appending steadily — so the seal is dispatched
    // before completing, with no model call and no extra turn. It runs BEFORE
    // the empty-completion guard, so a run whose seal produces a terminal
    // result is not misread as an unanswered empty turn.
    let sealing =
        Python::attach(|py| maybe_seal_longfile_at_voluntary_finish(py, held.bind(py).clone()))?;
    forward_all(shared, sealing).await?;

    // The model ended the turn with no visible text, no call and no reasoning,
    // and the run has neither an answer nor a terminal result. Sealing that as
    // completed loses the turn silently: nothing was appended, so a reload
    // shows a completed run with no answer. A bounded re-drive gives the model
    // another chance; once that is spent the run fails with a self-evident
    // reason rather than reporting the empty turn as a clean answer.
    let unanswered = Python::attach(|py| -> PyResult<bool> {
        let engine = held.bind(py);
        Ok(rc_snapshot(engine)?.empty_completion_guard_enabled
            && text_buffer.is_empty()
            && reasoning_buffer.is_empty()
            && !history_has_terminal_tool_result(engine.clone())?
            && !run_has_final_answer(engine.clone())?)
    })?;
    if unanswered {
        let within = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            let spent: i64 = engine
                .getattr("_empty_completion_redrive_count")?
                .extract()?;
            if spent >= rc_snapshot(engine)?.empty_completion_guard_max_redrives {
                return Ok(false);
            }
            engine.setattr("_empty_completion_redrive_count", spent + 1)?;
            Ok(true)
        })?;
        if within {
            *max_messages = (*max_messages).max(assistant_message_idx + 1);
            Python::attach(|py| append_empty_completion_redrive_nudge(py, held.bind(py).clone()))?;
            *current_context = rebuilt_context(shared, held).await?;
            let envelope = Python::attach(|py| {
                same_state_change(py, held.bind(py), "empty_completion_redrive")
            })?;
            emit(shared, envelope).await?;
            return Ok(NoTools::Restream);
        }
        let generator =
            Python::attach(|py| emit_empty_completion_terminal(py, held.bind(py).clone()))?;
        forward_all(shared, generator).await?;
        return Ok(NoTools::Returned);
    }

    let completing = Python::attach(|py| emit_voluntary_completion(py, held.bind(py).clone()))?;
    forward_all(shared, completing).await?;
    let settled = Python::attach(|py| maybe_run_settled_event(py, held.bind(py).clone()))?;
    if !Python::attach(|py| settled.bind(py).is_none()) {
        emit(shared, settled).await?;
    }
    let reloading = Python::attach(|py| reload_live_control(py, held.bind(py).clone()))?;
    await_py(shared, reloading).await?;
    let follow_up = Python::attach(|py| inject_follow_up_into_history(py, held.bind(py).clone()))?;
    if !Python::attach(|py| follow_up.bind(py).is_none()) {
        emit(shared, follow_up).await?;
        let persisting = Python::attach(|py| persist_live_control(py, held.bind(py).clone()))?;
        await_py(shared, persisting).await?;
        Python::attach(|py| held.bind(py).setattr("_run_settled_emitted", false))?;
        *max_messages = (*max_messages).max(assistant_message_idx + 1);
        *current_context = rebuilt_context(shared, held).await?;
        return Ok(NoTools::Restream);
    }
    Python::attach(|py| -> PyResult<()> {
        held.bind(py)
            .call_method1("transition_to", (loop_state(py, "COMPLETED")?,))?;
        Ok(())
    })?;
    Ok(NoTools::Returned)
}
/// How a round of dispatches ended.
enum Round {
    /// A call is waiting on someone.
    Approval,
    /// A stop landed and the turn was torn down.
    Cancelled,
    /// A terminal call ended the run.
    Terminal,
    /// The round finished; the loop opens another stream.
    Continue,
}

/// Dispatch everything this turn asked for, in the order it asked.
///
/// Concurrent-safe reads fan out, so one slow read does not serialise its
/// siblings' waits; delegations fan out under their own bounds. A tool that
/// mutates, that a hook could gate, or that could need approval stays serial,
/// so its causal order with sibling reads is what the model emitted and the
/// approval downgrade stays in one place.
///
/// Results land in the transcript in the order the model asked for them
/// whichever path ran them: a fan-out defers its transcript writes and the
/// batch is walked afterwards in the original order, and its envelopes go out
/// in that order too. Completion order is discarded.
async fn dispatch_round(
    shared: &Shared,
    held: &Py<PyAny>,
    pending_tool_calls: &[Py<PyAny>],
    assistant_message_idx: i64,
    max_messages: &mut i64,
) -> PyResult<Round> {
    // Computed once per turn: whether a given tool could be matched by any
    // enabled pre-tool hook. If it could, the tool stays serial so the approval
    // downgrade and the stop-on-first-pending rule live in one place. The
    // predicate costs one round-trip, taken before the batching begins.
    let predicate = Python::attach(|py| pre_tool_use_match_predicate(py, held.bind(py).clone()))?;
    let predicate = await_py(shared, predicate).await?;

    // Re-read AFTER that await: a stop landing during it is invisible to the
    // guard before the round and must still abort before anything is
    // dispatched.
    if stop_requested(held)? {
        cancel_teardown(shared, held).await?;
        return Ok(Round::Cancelled);
    }

    // Eligibility for every call up front, so the registry is consulted once
    // per call and the partition stays stable if it changes mid-turn.
    let (parallel_eligible, delegation_eligible, subagent_cap) =
        Python::attach(|py| -> PyResult<(Vec<bool>, Vec<bool>, i64)> {
            let engine = held.bind(py);
            let rc = rc_snapshot(engine)?;
            let predicate = predicate.bind(py);
            let predicate = if predicate.is_none() {
                None
            } else {
                Some(predicate.clone())
            };
            let mut parallel: Vec<bool> = Vec::new();
            let mut delegation: Vec<bool> = Vec::new();
            // With the fan-out off every call is marked ineligible and goes
            // through the serial path, which is otherwise identical.
            let cap = 1.max(rc.max_concurrent_subagents);
            for call in pending_tool_calls {
                let call = call.bind(py);
                parallel.push(
                    rc.parallel_read_tools_enabled
                        && is_parallel_safe_tool(engine.clone(), call.clone(), predicate.clone())?,
                );
                // A separate partition from the reads above, and disjoint from
                // it by construction: a delegation tool is never
                // concurrent-safe. Disabled entirely when the cap resolves
                // below two, since a cap of one IS the serial path.
                delegation.push(
                    cap >= 2
                        && is_delegation_parallel_safe(
                            engine.clone(),
                            call.clone(),
                            predicate.clone(),
                        )?,
                );
            }
            // Recorded once for the whole run, from the structural predicate
            // rather than from the eligibility above: that answers "may these
            // fan out", which a cap of one or a matching hook turns false
            // without making the call any less a delegation. Recorded here
            // rather than at the dispatch seam because the two paths reach that
            // seam through different code and only this line sees both.
            if !engine.getattr("_run_delegated")?.is_truthy()? {
                for call in pending_tool_calls {
                    if tool_is_delegation(engine.clone(), call.bind(py).clone())? {
                        engine.setattr("_run_delegated", true)?;
                        break;
                    }
                }
            }
            Ok((parallel, delegation, cap))
        })?;

    let n = pending_tool_calls.len();
    // Each batch is capped, so a turn that emits many parallel-safe reads
    // chunks into sub-batches — each independently snapshotted, gathered,
    // restored and replayed in the order the model asked — rather than fanning
    // out unbounded against a backend that degrades under load. Zero means
    // unlimited, which is expressed by a window as wide as the whole turn so it
    // never closes a batch early.
    let max_fanout = Python::attach(|py| -> PyResult<usize> {
        let configured = rc_snapshot(held.bind(py))?.parallel_read_tools_max_fanout;
        Ok(if configured > 0 {
            usize::try_from(configured).unwrap_or(n)
        } else {
            n
        })
    })?;

    let mut idx = 0usize;
    while idx < n {
        // Re-read before EACH step. A stop can land during a prior tool's own
        // await, or inside a gather. The guards before the loop only cover the
        // window before it starts; this one guarantees the loop never starts a
        // new tool or a new batch once a stop has been seen. What already ran
        // keeps its real results; what did not is paired by the teardown.
        if stop_requested(held)? {
            cancel_teardown(shared, held).await?;
            return Ok(Round::Cancelled);
        }
        if parallel_eligible[idx] {
            let batch_start = idx;
            while idx < n && parallel_eligible[idx] && (idx - batch_start) < max_fanout {
                idx += 1;
            }
            let batch = &pending_tool_calls[batch_start..idx];
            if batch.len() == 1 {
                // A batch of one goes through the serial dispatcher, so there
                // is no gather to pay for and the ordering is trivially right.
                match dispatch_serially(
                    shared,
                    held,
                    &batch[0],
                    assistant_message_idx,
                    max_messages,
                )
                .await?
                {
                    Serial::Approval => return Ok(Round::Approval),
                    Serial::Terminal => return Ok(Round::Terminal),
                    Serial::Injected => return Ok(Round::Continue),
                    Serial::Continue => continue,
                }
            }
            match dispatch_read_batch(shared, held, batch, assistant_message_idx, max_messages)
                .await?
            {
                Batch::Approval => return Ok(Round::Approval),
                Batch::Terminal => return Ok(Round::Terminal),
                Batch::Injected => return Ok(Round::Continue),
                Batch::Continue => continue,
            }
        }

        if delegation_eligible[idx] {
            // The maximal run of adjacent delegations.
            let mut delegation_end = idx;
            while delegation_end < n && delegation_eligible[delegation_end] {
                delegation_end += 1;
            }
            if delegation_end - idx >= 2 {
                let batch = &pending_tool_calls[idx..delegation_end];
                idx = delegation_end;
                match dispatch_delegation_batch(
                    shared,
                    held,
                    batch,
                    subagent_cap,
                    assistant_message_idx,
                    max_messages,
                )
                .await?
                {
                    Batch::Approval => return Ok(Round::Approval),
                    Batch::Terminal => return Ok(Round::Terminal),
                    Batch::Injected => return Ok(Round::Continue),
                    Batch::Continue => continue,
                }
            }
            // A group of exactly one falls through to the serial path below,
            // unchanged, with the index left where it is.
        }

        // The serial path. A run holding a tree slot that dispatches a single
        // delegation blocks on the child's whole run; that slot is released
        // around the join inside the dispatch itself, which every serial-style
        // delegation await funnels through, so this site needs no handling of
        // its own.
        let call = &pending_tool_calls[idx];
        idx += 1;
        match dispatch_serially(shared, held, call, assistant_message_idx, max_messages).await? {
            Serial::Approval => return Ok(Round::Approval),
            Serial::Terminal => return Ok(Round::Terminal),
            Serial::Injected => return Ok(Round::Continue),
            Serial::Continue => {}
        }
    }
    Ok(Round::Continue)
}

/// How one serial dispatch ended.
enum Serial {
    Approval,
    Terminal,
    /// A correction was injected; the round stops without the run ending.
    Injected,
    Continue,
}

/// Run one call on its own, and read what its result means for the round.
async fn dispatch_serially(
    shared: &Shared,
    held: &Py<PyAny>,
    call: &Py<PyAny>,
    assistant_message_idx: i64,
    max_messages: &mut i64,
) -> PyResult<Serial> {
    if forward_one_dispatch(shared, held, call).await? {
        return Ok(Serial::Approval);
    }
    // If the dispatch refused this terminal at the prose gate — leaving its
    // failed result and a correction — stop draining the rest of the batch: a
    // later sibling would put its result AFTER a user turn, which is not a
    // shape the transcript can carry. Break without ending the run; the loop
    // re-drives one corrective turn.
    if Python::attach(|py| prose_gate_just_injected(held.bind(py).clone()))? {
        *max_messages = (*max_messages).max(assistant_message_idx + 1);
        return Ok(Serial::Injected);
    }
    let call_id: String = Python::attach(|py| call.bind(py).getattr("id")?.extract())?;
    if !result_is_terminal(held, &call_id)? {
        return Ok(Serial::Continue);
    }
    if self_verify_injected(shared, held, assistant_message_idx, max_messages).await? {
        return Ok(Serial::Injected);
    }
    Ok(Serial::Terminal)
}

/// One bounded check of the answer before the run seals on it.
///
/// A corrective turn granted here must also be granted a turn to run in, or the
/// next round exceeds the budget and the run fails on the turn cap despite the
/// answer it already has.
async fn self_verify_injected(
    shared: &Shared,
    held: &Py<PyAny>,
    assistant_message_idx: i64,
    max_messages: &mut i64,
) -> PyResult<bool> {
    let checking =
        Python::attach(|py| maybe_inject_pre_terminal_self_verify(py, held.bind(py).clone()))?;
    let injected = await_py(shared, checking).await?;
    if !Python::attach(|py| injected.bind(py).is_truthy())? {
        return Ok(false);
    }
    *max_messages = (*max_messages).max(assistant_message_idx + 1);
    Ok(true)
}

/// How one fanned-out batch ended.
enum Batch {
    Approval,
    Terminal,
    Injected,
    Continue,
}

/// Run several reads at once, then walk them in the order the model asked.
async fn dispatch_read_batch(
    shared: &Shared,
    held: &Py<PyAny>,
    batch: &[Py<PyAny>],
    assistant_message_idx: i64,
    max_messages: &mut i64,
) -> PyResult<Batch> {
    // The helper bag's streak and satisfaction state is snapshotted BEFORE the
    // gather so it can be put back afterwards and the transitions replayed in
    // the order the model asked. Without that, the streak would track the order
    // the tools happened to finish in rather than the transcript's.
    let (snapshot, gathering) = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
        let engine = held.bind(py);
        let snapshot = snapshot_dispatcher_helper_state(py, engine.clone())?;
        let coroutines: Vec<Py<PyAny>> = batch
            .iter()
            .map(|call| {
                drain_dispatch_tool_deferred(
                    py,
                    engine.clone(),
                    call.bind(py).clone(),
                    None,
                    None,
                    None,
                )
            })
            .collect::<PyResult<Vec<_>>>()?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("return_exceptions", false)?;
        let gathering = py.import("asyncio")?.call_method(
            "gather",
            PyTuple::new(py, coroutines.iter().map(|item| item.bind(py)))?,
            Some(&kwargs),
        )?;
        Ok((snapshot, gathering.unbind()))
    })?;
    let results = await_py(shared, gathering).await?;
    Python::attach(|py| -> PyResult<()> {
        let engine = held.bind(py);
        // The parallel mutations are discarded; the replay below applies the
        // transcript-order transitions.
        restore_dispatcher_helper_state(py, engine.clone(), snapshot.bind(py).clone())?;
        warn(
            py,
            &format!(
                "DIAG query.parallel_batch.entered run={} tenant={} turn={} batch_size={} tools={}",
                run_id_of(engine)?,
                cfg(engine)?.getattr("tenant_id")?.str()?,
                turn_id_of(engine)?,
                batch.len(),
                batch
                    .iter()
                    .map(|call| call.bind(py).getattr("name")?.extract::<String>())
                    .collect::<PyResult<Vec<_>>>()?
                    .join(","),
            ),
        )
    })?;
    apply_batch(
        shared,
        held,
        batch,
        &results,
        "parallel batch",
        assistant_message_idx,
        max_messages,
    )
    .await
}

/// Run several delegations at once under the tree's own bounds.
async fn dispatch_delegation_batch(
    shared: &Shared,
    held: &Py<PyAny>,
    batch: &[Py<PyAny>],
    subagent_cap: i64,
    assistant_message_idx: i64,
    max_messages: &mut i64,
) -> PyResult<Batch> {
    // TWO nested bounds apply. The per-turn semaphore bounds the WIDTH of this
    // one leader turn's group; a fresh one is minted per turn, so on its own it
    // composes multiplicatively across depth — a two-deep tree of width W runs
    // up to W squared children at once. The tree budget, shared by reference
    // down the whole run tree, caps the SUM of concurrently executing children
    // across every nested group, so depth stops multiplying.
    //
    // The tree bound is deadlock-free by construction, which the naive scheme
    // — one shared semaphore held around each child's whole run — is not: a
    // parent pins its permit for the child's entire join while the child needs
    // permits for its own children, so at the cap the held permits starve the
    // nested acquires. Here a slot is acquired per child at the dispatch site,
    // and a run blocked awaiting its OWN children releases its slot for the
    // duration and takes it back after. So every holder is a run doing local
    // work, none is blocked on descendants, and no holder needs a further slot
    // to finish its current slice; the budget can never form a cycle.
    let (snapshot, permit, gathering) =
        Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>, Py<PyAny>)> {
            let engine = held.bind(py);
            let semaphore = py
                .import("asyncio")?
                .getattr("Semaphore")?
                .call1((subagent_cap,))?;
            let budget = resolve_subagent_tree_budget(py, engine.clone())?;
            let permit = resolve_subagent_tree_permit(py, engine.clone())?;
            let snapshot = snapshot_dispatcher_helper_state(py, engine.clone())?;
            // One stable id for THIS group, shared by every child and distinct
            // across groups and turns, so the parent's ledger can scope
            // same-path ordering per group and a later turn's group is never
            // frozen out by an earlier one.
            let dispatch_group: String = batch[0].bind(py).getattr("id")?.extract()?;
            let coroutines: Vec<Py<PyAny>> = batch
                .iter()
                .enumerate()
                .map(|(position, call)| {
                    dispatch_subagent_under_semaphore(
                        py,
                        engine.clone(),
                        call.bind(py).clone(),
                        semaphore.clone(),
                        budget.bind(py).clone(),
                        Some(i64::try_from(position).unwrap_or(0)),
                        Some(dispatch_group.clone()),
                    )
                })
                .collect::<PyResult<Vec<_>>>()?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("return_exceptions", true)?;
            let gathering = py.import("asyncio")?.call_method(
                "gather",
                PyTuple::new(py, coroutines.iter().map(|item| item.bind(py)))?,
                Some(&kwargs),
            )?;
            Ok((snapshot, permit, gathering.unbind()))
        })?;
    // Released before blocking on the children and taken back after, whether
    // the gather succeeded or raised — the crux of the deadlock-free scheme.
    // A no-op for a leader that holds no permit.
    let holds_permit = !Python::attach(|py| permit.bind(py).is_none());
    if holds_permit {
        let releasing = Python::attach(|py| {
            permit
                .bind(py)
                .call_method0("release_while_waiting")
                .map(Bound::unbind)
        })?;
        await_py(shared, releasing).await?;
    }
    let gathered = await_py(shared, gathering).await;
    if holds_permit {
        let taking =
            Python::attach(|py| permit.bind(py).call_method0("reacquire").map(Bound::unbind))?;
        await_py(shared, taking).await?;
    }
    let gathered = gathered?;
    Python::attach(|py| -> PyResult<()> {
        let engine = held.bind(py);
        restore_dispatcher_helper_state(py, engine.clone(), snapshot.bind(py).clone())?;
        warn(
            py,
            &format!(
                "DIAG query.parallel_subagents.entered run={} tenant={} turn={} batch_size={} cap={subagent_cap} tools={}",
                run_id_of(engine)?,
                cfg(engine)?.getattr("tenant_id")?.str()?,
                turn_id_of(engine)?,
                batch.len(),
                batch
                    .iter()
                    .map(|call| call.bind(py).getattr("name")?.extract::<String>())
                    .collect::<PyResult<Vec<_>>>()?
                    .join(","),
            ),
        )
    })?;
    // A child that RAISED becomes its own failed result so its siblings still
    // complete — the dispatcher normally returns a structured failure, so this
    // is defensive. Something that is not an ordinary exception is re-raised,
    // so a cancellation is never swallowed.
    let results = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = held.bind(py);
        let normalised = PyList::empty(py);
        for (call, raw) in batch.iter().zip(gathered.bind(py).try_iter()?) {
            let raw = raw?;
            let call = call.bind(py);
            if !raw.is_instance_of::<pyo3::exceptions::PyBaseException>() {
                normalised.append(raw)?;
                continue;
            }
            if !raw.is_instance(&py.get_type::<pyo3::exceptions::PyException>())? {
                return Err(PyErr::from_value(raw));
            }
            warn(
                py,
                &format!(
                    "DIAG query.parallel_subagents.child_raised run={} tenant={} turn={} tool={} call_id={} error={}",
                    run_id_of(engine)?,
                    cfg(engine)?.getattr("tenant_id")?.str()?,
                    turn_id_of(engine)?,
                    call.getattr("name")?.str()?,
                    call.getattr("id")?.str()?,
                    raw.get_type().name()?,
                ),
            )?;
            normalised.append(synthesize_delegation_error_result(
                py,
                engine.clone(),
                call.clone(),
                raw,
            )?)?;
        }
        Ok(normalised.into_any().unbind())
    })?;
    apply_batch(
        shared,
        held,
        batch,
        &results,
        "parallel subagent batch",
        assistant_message_idx,
        max_messages,
    )
    .await
}

/// Walk a finished batch in the order the model asked for it.
#[allow(clippy::too_many_arguments)]
async fn apply_batch(
    shared: &Shared,
    held: &Py<PyAny>,
    batch: &[Py<PyAny>],
    results: &Py<PyAny>,
    label: &str,
    assistant_message_idx: i64,
    max_messages: &mut i64,
) -> PyResult<Batch> {
    let mut approval_pending = false;
    let mut terminal_completed = false;
    let mut injected = false;
    let mut stop_draining = false;
    let pairs: Vec<(Py<PyAny>, Vec<Py<PyAny>>, Py<PyAny>)> = Python::attach(
        |py| -> PyResult<Vec<(Py<PyAny>, Vec<Py<PyAny>>, Py<PyAny>)>> {
            let mut out = Vec::new();
            for (call, result) in batch.iter().zip(results.bind(py).try_iter()?) {
                let result = result?;
                let events: Vec<Py<PyAny>> = result
                    .get_item(0)?
                    .try_iter()?
                    .map(|item| item.map(Bound::unbind))
                    .collect::<PyResult<Vec<_>>>()?;
                out.push((call.clone_ref(py), events, result.get_item(1)?.unbind()));
            }
            Ok(out)
        },
    )?;

    for (call, events, outcome) in pairs {
        let call_id: String = Python::attach(|py| call.bind(py).getattr("id")?.extract())?;
        if stop_draining {
            // Once a call in the batch has surfaced approval in the model's own
            // order, the rest are discarded so the stop-on-first rule holds.
            // They are concurrent-safe and non-destructive by construction, so
            // dropping their results changes nothing outside the runtime.
            Python::attach(|py| -> PyResult<()> {
                held.bind(py)
                    .call_method1("forget_tool_name", (&call_id,))?;
                Ok(())
            })?;
            continue;
        }
        if Python::attach(|py| outcome.bind(py).is_none()) {
            // Defensive: the dispatcher always ends with an outcome. The same
            // warning the serial path writes, so a silent drop is visible.
            Python::attach(|py| {
                warn(
                    py,
                    &format!("tool dispatcher returned no outcome for call_id={call_id} ({label})"),
                )
            })?;
            Python::attach(|py| -> PyResult<()> {
                held.bind(py)
                    .call_method1("forget_tool_name", (&call_id,))?;
                Ok(())
            })?;
            continue;
        }
        if Python::attach(|py| outcome.bind(py).getattr("approval_required")?.is_truthy())? {
            // The hook predicate steers anything a hook could gate onto the
            // serial path, so this only fires when a hook was added mid-turn or
            // one emitted approval for a tool its matchers do not mention. Only
            // the FIRST approval in the model's order is marked pending, which
            // is what the serial path does, and the rest of the batch is
            // discarded.
            Python::attach(|py| {
                let engine = held.bind(py);
                warn(
                    py,
                    &format!(
                        "DIAG query.parallel_batch.approval_first_pending run={} tenant={} turn={} tool={} call_id={call_id}",
                        run_id_of(engine)?,
                        cfg(engine)?.getattr("tenant_id")?.str()?,
                        turn_id_of(engine)?,
                        call.bind(py).getattr("name")?.str()?,
                    ),
                )
            })?;
            approval_pending = true;
            stop_draining = true;
            let mut seen = false;
            for envelope in events {
                let pending = Python::attach(|py| {
                    Ok::<bool, PyErr>(event_name(envelope.bind(py))? == "tool_call_pending")
                })?;
                if pending && !seen {
                    hold_for_approval(shared, held, &call_id).await?;
                    seen = true;
                }
                emit(shared, envelope).await?;
            }
            if !seen {
                hold_for_approval(shared, held, &call_id).await?;
            }
            // No result is appended for a call waiting on approval, the same as
            // the serial path, which stops before it touches the transcript.
            continue;
        }
        // A call the wind-down refused produced a failed outcome with no
        // dispatcher involved at all. The serial path appends that result and
        // returns without touching the error streak, so running the replay here
        // would take the failure path, charge the streak in a fan-out and not
        // serially, and overwrite the refusal's own reason with a generic one.
        // The refusal is recognised by re-reading the same predicate that
        // produced it — no terminal result has been appended for these, so it
        // still holds — and then the original envelopes and outcome are used
        // unchanged.
        if Python::attach(|py| {
            terminal_only_blocks(py, held.bind(py).clone(), call.bind(py).clone())
        })? {
            for envelope in events {
                emit(shared, envelope).await?;
            }
            // A refusal must not feed the repeated-error breaker either, which
            // is again what the serial path does by returning before it.
            Python::attach(|py| {
                apply_deferred_tool_history(
                    py,
                    held.bind(py).clone(),
                    call.bind(py).clone(),
                    outcome.bind(py).clone(),
                    false,
                )
            })?;
            continue;
        }
        // Replay the streak, the satisfaction and the cap against the real
        // helper bag in the model's own order, so the transcript and the next
        // turn's caps follow transcript order whatever order the tools finished
        // in.
        let adjusted = Python::attach(|py| -> PyResult<(Py<PyAny>, Vec<Py<PyAny>>)> {
            let engine = held.bind(py);
            warn(
                py,
                &format!(
                    "DIAG query.parallel_batch.helper_replay run={} tenant={} turn={} tool={} call_id={call_id} success={}",
                    run_id_of(engine)?,
                    cfg(engine)?.getattr("tenant_id")?.str()?,
                    turn_id_of(engine)?,
                    call.bind(py).getattr("name")?.str()?,
                    outcome.bind(py).getattr("success")?.str()?,
                ),
            )?;
            let adjusted = replay_dispatcher_helper_state(
                py,
                engine.clone(),
                call.bind(py).clone(),
                outcome.bind(py).clone(),
            )?;
            let rewritten = rewrite_deferred_tool_result_events(
                py,
                PyList::new(py, events.iter().map(|item| item.bind(py)))?.into_any(),
                adjusted.bind(py).clone(),
            )?;
            Ok((
                adjusted.clone_ref(py),
                rewritten
                    .bind(py)
                    .try_iter()?
                    .map(|item| item.map(Bound::unbind))
                    .collect::<PyResult<Vec<_>>>()?,
            ))
        })?;
        for envelope in adjusted.1 {
            emit(shared, envelope).await?;
        }
        Python::attach(|py| {
            apply_deferred_tool_history(
                py,
                held.bind(py).clone(),
                call.bind(py).clone(),
                adjusted.0.bind(py).clone(),
                true,
            )
        })?;
        let is_terminal = Python::attach(|py| -> PyResult<bool> {
            let name: String = call.bind(py).getattr("name")?.extract()?;
            dispatch_outcome_is_terminal(adjusted.0.bind(py).clone(), held.bind(py).clone(), &name)
        })?;
        if is_terminal {
            // One bounded check before the run seals. The "stop draining" flag
            // is set either way; which of the two other flags it is paired with
            // decides whether the round ends the run or re-drives a correction.
            if self_verify_injected(shared, held, assistant_message_idx, max_messages).await? {
                injected = true;
            } else {
                terminal_completed = true;
            }
            stop_draining = true;
        }
    }
    // One snapshot per batch rather than one per tool: the same persistence the
    // serial path does per call, batched to amortise the round-trip.
    let persisting = Python::attach(|py| {
        held.bind(py)
            .call_method0("_persist_snapshot")
            .map(Bound::unbind)
    })?;
    await_py(shared, persisting).await?;
    if approval_pending {
        return Ok(Batch::Approval);
    }
    if terminal_completed {
        return Ok(Batch::Terminal);
    }
    if injected {
        return Ok(Batch::Injected);
    }
    Ok(Batch::Continue)
}

// ---------------------------------------------------------------------------
// one turn
// ---------------------------------------------------------------------------

/// Restore the prompts a caller queued while the run was busy.
fn restore_queued(py: Python<'_>, engine: &Bound<'_, PyAny>) -> PyResult<String> {
    let restored = crate::runtime::live_control::restore_queued_prompts(py, engine.clone())?;
    let mut parts: Vec<String> = Vec::new();
    for item in restored.bind(py).try_iter()? {
        parts.push(item?.extract()?);
    }
    Ok(parts.join("\n\n"))
}

/// Drive one full turn, and put every envelope it produces on the wire.
///
/// The stop check at the top is a real checkpoint, not a formality: a run
/// resumed with a stop already requested can carry a call from the interrupted
/// turn that never got a result, so it is paired before the cancel terminal and
/// what is stored stays valid.
#[pyfunction]
#[pyo3(name = "_query_raw")]
fn query_raw(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move { drive_turn(&driven_shared, &held).await };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

async fn drive_turn(shared: &Shared, held: &Py<PyAny>) -> PyResult<()> {
    if stop_requested(held)? {
        let restored = Python::attach(|py| -> PyResult<(String, Py<PyAny>)> {
            let engine = held.bind(py);
            pair_dangling_calls(py, engine)?;
            let restored = restore_queued(py, engine)?;
            Ok((restored, persist_live_control(py, engine.clone())?))
        })?;
        await_py(shared, restored.1).await?;
        let aborted = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let engine = held.bind(py);
            let kwargs = PyDict::new(py);
            kwargs.set_item("kind", "abort")?;
            kwargs.set_item("input_tokens", 0_i64)?;
            kwargs.set_item("output_tokens", 0_i64)?;
            kwargs.set_item("success", false)?;
            Ok(py
                .import("protocore.runtime.correctness_bind")?
                .call_method("commit_usage", (engine,), Some(&kwargs))?
                .unbind())
        })?;
        if !Python::attach(|py| aborted.bind(py).is_none()) {
            emit(shared, aborted).await?;
        }
        let closing = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
            let engine = held.bind(py);
            let cancelled = loop_state(py, "CANCELLED")?;
            let change = emit_state_change(
                py,
                engine.clone(),
                engine.getattr("state")?,
                cancelled.bind(py).clone(),
                "stop_before_start",
            )?;
            engine.call_method1("transition_to", (cancelled,))?;
            let stop = event(
                py,
                EventType::MessageStop,
                &run_id_of(engine)?,
                payload(vec![
                    ("turn_id", Value::from(turn_id_of(engine)?)),
                    ("stop_reason", Value::from("cancelled")),
                    ("restored_queue_text", Value::from(restored.0.clone())),
                ]),
            )?;
            Ok((change, stop))
        })?;
        emit(shared, closing.0).await?;
        emit(shared, closing.1).await?;
        return Ok(());
    }

    let opened = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
        let engine = held.bind(py);
        if !engine
            .getattr("state")?
            .is(loop_state(py, "PENDING")?.bind(py))
        {
            return Ok(None);
        }
        engine.call_method1("transition_to", (loop_state(py, "RUNNING")?,))?;
        Ok(Some(event(
            py,
            EventType::StateChanged,
            &run_id_of(engine)?,
            payload(vec![
                ("from", Value::from("pending")),
                ("to", Value::from("running")),
            ]),
        )?))
    })?;
    if let Some(envelope) = opened {
        emit(shared, envelope).await?;
    }

    let populating = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = held.bind(py);
        engine.call_method0("reset_block_idx")?;
        engine.getattr("total_usage")?.call_method0("reset_turn")?;
        if let Ok(persister) = engine.getattr("persist_session_history")
            && persister.is_callable()
        {
            persister.call1((engine,))?;
        }
        populate_discovered_rules(py, engine.clone())
    })?;
    await_py(shared, populating).await?;

    let resumed = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
        let engine = held.bind(py);
        let mut out: Vec<Py<PyAny>> = Vec::new();
        if !rc_snapshot(engine)?.intent_settlement_enabled
            || !engine.getattr("open_intents")?.is_truthy()?
        {
            return Ok(out);
        }
        let intents = py.import("protocore.runtime.intent")?;
        let open = intents.call_method1(
            "resume_open_intents",
            (PyList::new(
                py,
                engine
                    .getattr("open_intents")?
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?,),
        )?;
        engine.setattr("open_intents", &open)?;
        let bind = py.import("protocore.runtime.correctness_bind")?;
        for item in open.try_iter()? {
            let item = item?;
            if item.getattr("status")?.str()?.extract::<String>()? != "interrupted" {
                continue;
            }
            out.push(event(
                py,
                EventType::IntentCommitted,
                &run_id_of(engine)?,
                payload(vec![
                    ("status", Value::from("interrupted")),
                    ("operation_id", py_to_value(&item.getattr("operation_id")?)?),
                ]),
            )?);
            for recovered in bind
                .call_method1("mark_intent_recovery", (engine, &item))?
                .try_iter()?
            {
                out.push(recovered?.unbind());
            }
        }
        bind.call_method1("persist_correctness", (engine,))?;
        Ok(out)
    })?;
    for envelope in resumed {
        emit(shared, envelope).await?;
    }

    let before_run = Python::attach(|py| -> PyResult<(String, Py<PyAny>)> {
        let engine = held.bind(py);
        let hooked = PyDict::new(py);
        hooked.set_item("run_id", run_id_of(engine)?)?;
        let fired = py
            .import("protocore.runtime.correctness_bind")?
            .call_method1("fire_typed_hook", (engine, "before_run", hooked))?;
        Ok((
            fired.get_item(0)?.getattr("decision")?.extract()?,
            fired.get_item(1)?.unbind(),
        ))
    })?;
    if !Python::attach(|py| before_run.1.bind(py).is_none()) {
        emit(shared, before_run.1).await?;
    }
    if before_run.0 == "deny" {
        let stop = Python::attach(|py| {
            event(
                py,
                EventType::MessageStop,
                &run_id_of(held.bind(py))?,
                payload(vec![
                    ("stop_reason", Value::from("hook_denied")),
                    ("hook", Value::from("before_run")),
                ]),
            )
        })?;
        emit(shared, stop).await?;
        return Ok(());
    }

    let checkpoint = Python::attach(|py| -> PyResult<Option<(Py<PyAny>, Py<PyAny>)>> {
        let engine = held.bind(py);
        let rc = rc_snapshot(engine)?;
        if !rc.compaction_manual_enabled {
            return Ok(None);
        }
        let latest = engine.getattr("latest_user_message")?;
        if latest.is_none() {
            return Ok(None);
        }
        let text: String = latest.getattr("text")?.extract()?;
        let trimmed = text.trim_start();
        if !trimmed.starts_with("/compact") {
            return Ok(None);
        }
        let instructions = trimmed["/compact".len()..].trim();
        let kwargs = PyDict::new(py);
        kwargs.set_item("keep_recent_turns", rc.compaction_keep_recent_turns)?;
        kwargs.set_item("instructions", instructions)?;
        kwargs.set_item("reason", "manual")?;
        kwargs.set_item("enabled", true)?;
        kwargs.set_item(
            "tracked_tool_names",
            rc_of(engine)?.getattr("compaction_tracked_tool_names")?,
        )?;
        let built = py
            .import("protocore.runtime.compact_checkpoint")?
            .call_method(
                "build_checkpoint",
                (engine.getattr("history")?,),
                Some(&kwargs),
            )?;
        if built.is_none() {
            return Ok(None);
        }
        engine.setattr("compact_checkpoint", &built)?;
        if let Ok(persister) = engine.getattr("persist_session_history")
            && persister.is_callable()
        {
            persister.call1((engine,))?;
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("kind", "compaction")?;
        kwargs.set_item("input_tokens", 0_i64)?;
        kwargs.set_item("output_tokens", 0_i64)?;
        kwargs.set_item("success", true)?;
        let usage = py
            .import("protocore.runtime.correctness_bind")?
            .call_method("commit_usage", (engine,), Some(&kwargs))?;
        let recorded = event(
            py,
            EventType::CompactCheckpoint,
            &run_id_of(engine)?,
            match py_to_value(&built.call_method0("to_dict")?)? {
                Value::Object(map) => map,
                _ => Map::new(),
            },
        )?;
        Ok(Some((usage.unbind(), recorded)))
    })?;
    if let Some((usage, recorded)) = checkpoint {
        if !Python::attach(|py| usage.bind(py).is_none()) {
            emit(shared, usage).await?;
        }
        emit(shared, recorded).await?;
    }

    // A transcript already past the emergency cliff at the start of a turn is
    // compacted unconditionally rather than through the routine gate, so the
    // payload is shrunk hard before the first stream.
    let compaction = Python::attach(|py| -> PyResult<Option<bool>> {
        let engine = held.bind(py);
        let emergency = rc_snapshot(engine)?.compaction_emergency_proactive_enabled
            && engine
                .call_method0("needs_emergency_compaction")?
                .is_truthy()?;
        if emergency {
            return Ok(Some(true));
        }
        if engine.call_method0("needs_compaction")?.is_truthy()? {
            return Ok(Some(false));
        }
        Ok(None)
    })?;
    if let Some(emergency) = compaction {
        let generator = Python::attach(|py| {
            run_compaction(
                py,
                held.bind(py).clone(),
                emergency,
                if emergency {
                    "proactive_emergency".to_string()
                } else {
                    "routine".to_string()
                },
                None,
            )
        })?;
        forward_all(shared, generator).await?;
        // A compaction that ran out of room fails the run. A call the last kept
        // turn carries with no result is paired before the snapshot.
        let failed = Python::attach(|py| -> PyResult<bool> {
            let engine = held.bind(py);
            Ok(engine
                .getattr("state")?
                .is(loop_state(py, "FAILED")?.bind(py)))
        })?;
        if failed {
            let stop = Python::attach(|py| {
                let engine = held.bind(py);
                pair_dangling_calls(py, engine)?;
                event(
                    py,
                    EventType::MessageStop,
                    &run_id_of(engine)?,
                    payload(vec![
                        ("turn_id", Value::from(turn_id_of(engine)?)),
                        ("stop_reason", Value::from("error")),
                    ]),
                )
            })?;
            emit(shared, stop).await?;
            return Ok(());
        }
    }

    let hooking = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = held.bind(py);
        let hooked = PyDict::new(py);
        hooked.set_item("run_id", run_id_of(engine)?)?;
        hooked.set_item("tenant_id", cfg(engine)?.getattr("tenant_id")?)?;
        let latest = engine.getattr("latest_user_message")?;
        hooked.set_item(
            "message",
            if latest.is_none() {
                py.None().into_bound(py)
            } else {
                let kwargs = PyDict::new(py);
                kwargs.set_item("mode", "json")?;
                latest.call_method("model_dump", (), Some(&kwargs))?
            },
        )?;
        let hook_event = py
            .import("protocore.contracts.hooks")?
            .getattr("HookEvent")?
            .getattr("user_prompt_submit")?;
        safe_hook_invoke(py, engine.clone(), hook_event, hooked.into_any())
    })?;
    let hook_result = await_py(shared, hooking).await?;
    let denied = Python::attach(|py| -> PyResult<(bool, Py<PyAny>)> {
        let engine = held.bind(py);
        let result = hook_result.bind(py);
        let action = result.getattr("action")?;
        let deny = py
            .import("protocore.contracts.hooks")?
            .getattr("HookActionKind")?
            .getattr("DENY")?;
        let denied = action.eq(&deny)?;
        let fired = event(
            py,
            EventType::HookFired,
            &run_id_of(engine)?,
            payload(vec![
                (
                    "hook_event",
                    Value::from(
                        py.import("protocore.contracts.hooks")?
                            .getattr("HookEvent")?
                            .getattr("user_prompt_submit")?
                            .getattr("value")?
                            .extract::<String>()?,
                    ),
                ),
                (
                    "outcome",
                    Value::from(if denied { "deny" } else { "success" }),
                ),
            ]),
        )?;
        Ok((denied, fired))
    })?;
    emit(shared, denied.1).await?;
    if denied.0 {
        let closing = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>, Py<PyAny>)> {
            let engine = held.bind(py);
            // A resumed transcript can already carry a call with no result
            // when a hook denies the turn; pairing it keeps what is stored
            // valid for a later resume.
            pair_dangling_calls(py, engine)?;
            let from_state = engine.getattr("state")?;
            let failed = loop_state(py, "FAILED")?;
            engine.call_method1("transition_to", (failed.bind(py),))?;
            let reason: String = hook_result
                .bind(py)
                .getattr("reason")?
                .extract::<Option<String>>()?
                .unwrap_or_else(|| "hook_denied".to_string());
            let change = emit_state_change(
                py,
                engine.clone(),
                from_state,
                failed.bind(py).clone(),
                &reason,
            )?;
            let message: String = hook_result
                .bind(py)
                .getattr("reason")?
                .extract::<Option<String>>()?
                .unwrap_or_else(|| "blocked by policy".to_string());
            let error = event(
                py,
                EventType::Error,
                &run_id_of(engine)?,
                payload(vec![
                    ("kind", Value::from("hook_denied")),
                    ("message", Value::from(message)),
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
            Ok((change, error, stop))
        })?;
        emit(shared, closing.0).await?;
        emit(shared, closing.1).await?;
        emit(shared, closing.2).await?;
        return Ok(());
    }

    // The surface applies the floor, so the core file tools survive a clipped
    // retrieval on a live run.
    let surface = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = held.bind(py);
        let kwargs = PyDict::new(py);
        kwargs.set_item("tenant_id", cfg(engine)?.getattr("tenant_id")?)?;
        kwargs.set_item("policy", engine.getattr("effective_tool_policy")?)?;
        let latest = engine.getattr("latest_user_message")?;
        kwargs.set_item(
            "query",
            if latest.is_none() {
                PyString::new(py, "").into_any()
            } else {
                latest.getattr("text")?
            },
        )?;
        kwargs.set_item("top_k", rc_snapshot(engine)?.tool_retrieval_top_k)?;
        Ok(PyList::new(
            py,
            engine
                .getattr("tools")?
                .call_method("compute_effective_surface", (), Some(&kwargs))?
                .try_iter()?
                .collect::<PyResult<Vec<_>>>()?,
        )?
        .into_any()
        .unbind())
    })?;

    // The skill catalog is built ONCE per run and cached, so the static prefix
    // is byte-identical across turns and the prompt cache survives.
    let catalog = Python::attach(|py| ensure_run_skill_catalog(py, held.bind(py).clone()))?;
    let catalog = await_py(shared, catalog).await?;
    let catalog: String = Python::attach(|py| -> PyResult<String> {
        let engine = held.bind(py);
        let mut block: String = catalog.bind(py).extract()?;
        if !rc_snapshot(engine)?.rules_discovery_enabled
            || !engine.getattr("active_rule_paths")?.is_truthy()?
        {
            return Ok(block);
        }
        let bodies = py
            .import("protocore.runtime.rules_activation")?
            .call_method1(
                "bodies_for_prompt",
                (
                    PyList::new(
                        py,
                        engine
                            .getattr("discovered_rules")?
                            .try_iter()?
                            .collect::<PyResult<Vec<_>>>()?,
                    )?,
                    engine.getattr("active_rule_paths")?,
                    rc_of(engine)?,
                ),
            )?;
        let mut rendered: Vec<String> = Vec::new();
        for body in bodies.try_iter()? {
            rendered.push(body?.extract()?);
        }
        if rendered.is_empty() {
            return Ok(block);
        }
        if !block.is_empty() {
            block.push('\n');
        }
        block.push_str(&rendered.join("\n"));
        Ok(block)
    })?;

    // The loaded bundles are rebuilt EVERY turn from THIS turn's message — a
    // trigger reference loads the whole skill body — and are not cached.
    let loading = Python::attach(|py| -> PyResult<Option<Py<PyAny>>> {
        let engine = held.bind(py);
        let store = engine.getattr("skills")?;
        let latest = engine.getattr("latest_user_message")?;
        if store.is_none() || latest.is_none() {
            engine.setattr("_skill_loaded_bundles", PyList::empty(py))?;
            return Ok(None);
        }
        let text: String = latest.getattr("text")?.extract()?;
        Ok(Some(load_triggered_skill_bodies(
            py,
            engine.clone(),
            store,
            &text,
        )?))
    })?;
    if let Some(loading) = loading {
        let bundles = await_py(shared, loading).await?;
        Python::attach(|py| {
            held.bind(py)
                .setattr("_skill_loaded_bundles", bundles.bind(py))
        })?;
    }

    let built = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
        let engine = held.bind(py);
        let read = llm_history(py, engine.clone())?;
        let read = read.bind(py);
        let kwargs = PyDict::new(py);
        kwargs.set_item("history", read.get_item(0)?)?;
        kwargs.set_item("tools", surface.bind(py))?;
        kwargs.set_item(
            "system_prompt_sections",
            cfg(engine)?.getattr("system_prompt_sections")?,
        )?;
        kwargs.set_item("skill_index_block", &catalog)?;
        kwargs.set_item("skills_loaded", engine.getattr("_skill_loaded_bundles")?)?;
        let context =
            engine
                .getattr("context_manager")?
                .call_method("build_context", (), Some(&kwargs))?;
        Ok((context.unbind(), read.get_item(1)?.unbind()))
    })?;
    let (mut context, evicted) = built;
    if Python::attach(|py| evicted.bind(py).is_truthy())? {
        let envelope = Python::attach(|py| {
            event(
                py,
                EventType::ToolResultEvicted,
                &run_id_of(held.bind(py))?,
                payload(vec![("tool_call_ids", py_to_value(evicted.bind(py))?)]),
            )
        })?;
        emit(shared, envelope).await?;
    }

    // The first assistant round's wire id is opened HERE, after every terminal
    // above — each of which keeps the unsuffixed id — and BEFORE the strategy's
    // own step. That step reads the run's turn id, and a reader keys the
    // planning frame by it and later merges the first message start into it, so
    // the two must share one id. Opening the round advances it and restarts the
    // block numbering; later rounds advance inside the loop. No terminal above
    // emits a content block, so the earlier reset and this restart agree.
    Python::attach(|py| -> PyResult<()> {
        held.bind(py).call_method0("begin_wire_round")?;
        Ok(())
    })?;

    // The single branch on the run's mode. Direct contributes nothing; deep
    // runs its planning step, emits one reasoning envelope and records the
    // plan. The shared loop below then drives the real action with the full
    // surface — dispatch, pairing, repair, loop detection and the terminal gate
    // all stay shared.
    let (strategy, history_len_before_plan) =
        Python::attach(|py| -> PyResult<(Py<PyAny>, usize)> {
            let engine = held.bind(py);
            let run_mode: String = cfg(engine)?.getattr("run_mode")?.extract()?;
            let strategy = py
                .import("protocore.runtime.loop_strategies")?
                .call_method1("select_strategy", (run_mode,))?;
            Ok((strategy.unbind(), history_messages(engine)?.len()))
        })?;
    let preparing = Python::attach(|py| -> PyResult<Py<PyAny>> {
        Ok(strategy
            .bind(py)
            .call_method1("prepare_turn", (held.bind(py), context.bind(py)))?
            .unbind())
    })?;
    forward_all(shared, preparing).await?;
    let planned = Python::attach(|py| -> PyResult<bool> {
        Ok(history_messages(held.bind(py))?.len() != history_len_before_plan)
    })?;
    if planned {
        // The plan was recorded, so the payload is rebuilt for the action
        // stream. The surface and the skill blocks are unchanged — the same
        // message — so only the transcript is refreshed.
        context = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let engine = held.bind(py);
            let read = llm_history(py, engine.clone())?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("history", read.bind(py).get_item(0)?)?;
            kwargs.set_item("tools", surface.bind(py))?;
            kwargs.set_item(
                "system_prompt_sections",
                cfg(engine)?.getattr("system_prompt_sections")?,
            )?;
            kwargs.set_item("skill_index_block", &catalog)?;
            kwargs.set_item("skills_loaded", engine.getattr("_skill_loaded_bundles")?)?;
            Ok(engine
                .getattr("context_manager")?
                .call_method("build_context", (), Some(&kwargs))?
                .unbind())
        })?;
    }

    // The assistant-message loop drains its own pending envelopes — a failure
    // path emits a state change, then an error, then a stop — so nothing here
    // short-circuits on a stop or a terminal state mid-drain. Cutting it short
    // would swallow those and leave the wire shape broken.
    drive_assistant_message(shared, held, context).await?;

    // The loop already drove the run to a terminal state, so there is nothing
    // left to emit; the run's own teardown persists what is stored. A terminal
    // state has no outgoing edges, so a stop after one must not transition
    // again.
    if Python::attach(|py| held.bind(py).getattr("is_terminal")?.is_truthy())? {
        let settled = Python::attach(|py| maybe_run_settled_event(py, held.bind(py).clone()))?;
        if !Python::attach(|py| settled.bind(py).is_none()) {
            emit(shared, settled).await?;
        }
        return Ok(());
    }

    // Stopped, but not terminal — the cancel is synthesised cleanly. A call
    // already emitted that never received a result is paired first: what is
    // stored is what a resume elsewhere replays, and an unanswered call there
    // is refused by the provider.
    if stop_requested(held)? {
        let restored = Python::attach(|py| -> PyResult<(String, Py<PyAny>)> {
            let engine = held.bind(py);
            pair_dangling_calls(py, engine)?;
            let restored = restore_queued(py, engine)?;
            Ok((restored, persist_live_control(py, engine.clone())?))
        })?;
        await_py(shared, restored.1).await?;
        let closing = Python::attach(|py| -> PyResult<(Py<PyAny>, Py<PyAny>)> {
            let engine = held.bind(py);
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
                    ("restored_queue_text", Value::from(restored.0.clone())),
                ]),
            )?;
            Ok((change, stop))
        })?;
        emit(shared, closing.0).await?;
        emit(shared, closing.1).await?;
        return Ok(());
    }

    if Python::attach(|py| -> PyResult<bool> {
        let engine = held.bind(py);
        Ok(engine
            .getattr("state")?
            .is(loop_state(py, "AWAITING")?.bind(py)))
    })? {
        return Ok(());
    }

    let settled = Python::attach(|py| maybe_run_settled_event(py, held.bind(py).clone()))?;
    if !Python::attach(|py| settled.bind(py).is_none()) {
        emit(shared, settled).await?;
    }
    Ok(())
}

/// The body of the public entry, split out so the reset above stays eager.
#[pyfunction]
#[pyo3(name = "_projected_turn_events")]
fn projected_turn_events(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let held = engine.unbind();
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let raw = Python::attach(|py| query_raw(py, held.bind(py).clone()))?;
        let iterator = Python::attach(|py| aiter_of(raw.bind(py)));
        while let Some(item) = next_item(&driven_shared, &iterator).await? {
            let projected = Python::attach(|py| -> PyResult<Vec<Py<PyAny>>> {
                held.bind(py)
                    .call_method1("_project_public_turn_event", (item.bind(py),))?
                    .try_iter()?
                    .map(|value| value.map(Bound::unbind))
                    .collect()
            })?;
            for envelope in projected {
                emit(&driven_shared, envelope).await?;
            }
        }
        Ok(())
    };
    Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
}

/// Drive one already-prepared turn through the public delivery boundary.
///
/// The run's own entry owns admitting the message — the input, the turn
/// number, the clock and the turn-start snapshot — and then consumes the same
/// private generator directly. This lower-level entry leaves that admission to
/// its caller, but it must never become an alternate route around
/// verification-gated delivery, and it must never become one around the turn
/// boundary either: the per-turn counters and latches, which a caller cannot
/// reach because they are private to the run, this entry puts back itself.
/// Without that, a turn opened here on a run nudged in an earlier turn began
/// already finalising and deleted its own answer as post-answer narration.
///
/// That is the reset state only, and the sentence is deliberately not the
/// general rule "everything private belongs to the entry". Two private
/// obligations of the run's own entry are still skipped here, and a caller
/// driving this one inherits them: the turn's task is never bound, so a stop
/// has no handle to cancel through and only its cooperative flag fires; and no
/// turn-start or turn-end snapshot is persisted, so a turn driven here has no
/// resume point elsewhere. Both are reachable work rather than accepted design;
/// they are named so the next reader does not take the reset guarantee for a
/// wider one.
///
/// Deliberately NOT an async generator. The run's own entry is one, so its
/// reset lands on the first step rather than at the call — harmless there
/// because every live caller iterates immediately, but a caveat that stops
/// being harmless once it holds at more than one entry. Returning the generator
/// instead of being one makes the reset here happen when this is called, so
/// there is still exactly one place where a built-but-not-yet-iterated turn
/// carries last turn's state.
#[pyfunction]
fn query(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    engine.call_method0("_reset_per_turn_state")?;
    projected_turn_events(py, engine)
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
    m.add(
        "_HELPERS_METADATA_KEY",
        loop_decisions::HELPERS_METADATA_KEY,
    )?;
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
    m.add_function(wrap_pyfunction!(
        has_visible_assistant_prose_after_work_py,
        &m
    )?)?;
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
    m.add_function(wrap_pyfunction!(
        apply_terminal_synthesis_output_reserve,
        &m
    )?)?;
    m.add_function(wrap_pyfunction!(resolved_terminal_tool_nudge_text, &m)?)?;
    m.add_function(wrap_pyfunction!(append_terminal_tool_nudge, &m)?)?;
    m.add_function(wrap_pyfunction!(append_answer_floor_repair_turn, &m)?)?;
    m.add_function(wrap_pyfunction!(finalize_prose_gate_applies, &m)?)?;
    m.add_function(wrap_pyfunction!(plain_stop_answer_floor_applies, &m)?)?;
    m.add_function(wrap_pyfunction!(
        preserve_completed_answer_on_stream_error,
        &m
    )?)?;
    m.add_function(wrap_pyfunction!(complete_run_on_preserved_answer, &m)?)?;
    m.add_function(wrap_pyfunction!(append_empty_completion_redrive_nudge, &m)?)?;
    m.add_function(wrap_pyfunction!(emit_empty_completion_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(emit_tool_precondition_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(observed_ref_ledger_refs, &m)?)?;
    m.add_function(wrap_pyfunction!(observed_ref_ledger_size, &m)?)?;
    m.add_function(wrap_pyfunction!(run_has_final_answer, &m)?)?;
    m.add_function(wrap_pyfunction!(this_run_messages, &m)?)?;
    m.add_function(wrap_pyfunction!(this_run_model_turns, &m)?)?;
    m.add_function(wrap_pyfunction!(
        has_visible_assistant_prose_after_work,
        &m
    )?)?;
    m.add_function(wrap_pyfunction!(visible_answer_after_work, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_name_for_call_id, &m)?)?;
    m.add_function(wrap_pyfunction!(history_has_tool_result, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_only_error_message, &m)?)?;
    m.add_function(wrap_pyfunction!(answer_narration_split_active, &m)?)?;
    m.add_function(wrap_pyfunction!(settled_narration_split, &m)?)?;
    m.add_function(wrap_pyfunction!(tool_call_continues_run, &m)?)?;
    m.add_function(wrap_pyfunction!(transient_retry_backoff_seconds, &m)?)?;
    m.add_function(wrap_pyfunction!(
        tool_result_content_with_finalization_hint,
        &m
    )?)?;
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
    m.add_function(wrap_pyfunction!(
        assert_history_has_matching_pending_tool_use,
        &m
    )?)?;
    m.add_function(wrap_pyfunction!(emit_llm_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(handle_context_window_exceeded, &m)?)?;
    m.add_function(wrap_pyfunction!(pre_tool_use_match_predicate, &m)?)?;
    m.add_function(wrap_pyfunction!(dispatch_subagent_under_semaphore, &m)?)?;
    m.add_function(wrap_pyfunction!(maybe_inject_pre_terminal_self_verify, &m)?)?;
    m.add_function(wrap_pyfunction!(drain_dispatch_tool_deferred, &m)?)?;
    m.add_function(wrap_pyfunction!(dispatch_tool, &m)?)?;
    m.add_function(wrap_pyfunction!(salvage_truncated_write_to_disk, &m)?)?;
    m.add_function(wrap_pyfunction!(
        maybe_seal_longfile_at_voluntary_finish,
        &m
    )?)?;
    m.add_function(wrap_pyfunction!(maybe_drive_longfile_convergence, &m)?)?;
    m.add_function(wrap_pyfunction!(resume_approved_tool, &m)?)?;
    m.add_function(wrap_pyfunction!(replay_dispatcher_helper_state, &m)?)?;
    m.add_function(wrap_pyfunction!(stream_one_assistant_message, &m)?)?;
    m.add_function(wrap_pyfunction!(query_raw, &m)?)?;
    m.add_function(wrap_pyfunction!(projected_turn_events, &m)?)?;
    m.add_function(wrap_pyfunction!(query, &m)?)?;
    // The bounds the finalisation reason is admitted under, and the pattern a
    // command reference is read with, both stated where a reader of the module
    // finds them rather than only inside the code that applies them.
    m.add("_FINALIZATION_REASON_MAX_LEN", 64_i64)?;
    let re = m.py().import("re")?;
    m.add(
        "_FINALIZATION_REASON_TOKEN_RE",
        re.call_method1("compile", (r"\A[A-Za-z0-9][A-Za-z0-9 _.-]*\Z",))?,
    )?;
    m.add(
        "_COMMAND_NAME_PATTERN",
        re.call_method1(
            "compile",
            (
                r"<command-name>([^<\s][^<]*?)</command-name>",
                re.getattr("IGNORECASE")?,
            ),
        )?,
    )?;
    m.add(
        "_logger",
        m.py()
            .import("protocore.logging_utils")?
            .call_method1("get_logger", (LOGGER_NAME,))?,
    )?;
    m.add_class::<StreamAttemptResult>()?;
    m.add_function(wrap_pyfunction!(drive_one_stream, &m)?)?;
    m.add_class::<HookMatchPredicate>()?;
    m.add_class::<AdmitEvidence>()?;
    m.add(
        "HelperStateTooDeep",
        m.py().get_type::<HelperStateTooDeep>(),
    )?;
    m.add(
        "_DISPATCHER_HELPER_KEYS_TO_SNAPSHOT",
        PyTuple::new(m.py(), DISPATCHER_HELPER_KEYS_TO_SNAPSHOT)?,
    )?;
    m.add(
        "_OBSERVED_REF_LEDGER_HELPER_KEY",
        loop_decisions::OBSERVED_REF_LEDGER_HELPER_KEY,
    )?;
    m.add(
        "_CONTENT_READ_LEDGER_HELPER_KEY",
        loop_decisions::CONTENT_READ_LEDGER_HELPER_KEY,
    )?;
    m.add(
        "_HEARTBEAT_OBSERVED_UNAVAILABLE",
        loop_decisions::HEARTBEAT_OBSERVED_UNAVAILABLE,
    )?;
    m.add(
        "_TERMINAL_TOOL_ANSWER_ARG_NAMES",
        PyTuple::new(m.py(), TERMINAL_TOOL_ANSWER_ARG_NAMES)?,
    )?;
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
