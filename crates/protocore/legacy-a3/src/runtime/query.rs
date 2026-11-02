// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The turn loop's own decisions.
//!
//! One invocation of the loop is one turn: stop-check and phase change,
//! compaction if the prompt has outgrown its room, the context bundle, the
//! stream of provider deltas translated into the envelopes a reader sees, the
//! tool calls collected and dispatched, and round after round until the model
//! stops calling tools — then the stop event and the terminal phase.
//!
//! This module holds the parts of that which are decisions rather than
//! orchestration: what a block's visibility is, whether a failure may be
//! answered by moving to another provider, how long to wait before a retry,
//! what a tool result says to the model when the tool gave up. Each is a pure
//! function of what it is handed, so each can be read, tested and argued about
//! without a provider, an event loop or a run.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::contracts::llm::ProviderDeltaKind;
use crate::contracts::runtime_constants::RuntimeConstants;
use crate::contracts::tool_chunking::{CHUNKABLE_CONTENT_FIELD, is_chunkable_content_mutation};
use crate::contracts::types::{
    BlockVisibility, ContentBlock, Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    SESSION_HISTORY_SEED_METADATA_KEY, SYNTHETIC_RECOVERY_METADATA_KEY, TERMINAL_TOOL_METADATA_KEY,
    utc_now,
};
use crate::runtime::answer_narration::leading_narration_span;
use crate::runtime::tool_dispatch::{
    DISPATCH_STRUCTURED_ERROR_METADATA_KEY, STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY,
    STRUCTURED_ERROR_REASON_KEY,
};

/// The terminal `kind` for a failure that is this process, not the upstream.
///
/// Every failure outside the provider family lands here — a parser bug, a
/// runaway recursion, a missing attribute in the loop. Kept distinct from a
/// provider failure because the two demand opposite responses: one is a reason
/// to try a different endpoint, and this is a reason to read a traceback.
/// Conflating them made the provider-failure metric count our own bugs, and
/// made the one record of a real crash say the upstream had failed.
pub const INTERNAL_ERROR_KIND: &str = "internal_error";

// ---------------------------------------------------------------------------
// moving to another provider
// ---------------------------------------------------------------------------

/// The classifier verdicts a run may answer by moving down the provider chain.
///
/// Every one of them is a statement about the endpoint rather than about the
/// request: a quota, a credential, a model the endpoint does not serve, an
/// overloaded box. A verdict about the request itself would fail identically
/// on the next rung, so it is not here.
pub const PROVIDER_ADVANCE_REASONS: [&str; 8] = [
    "auth",
    "auth_permanent",
    "billing",
    "model_not_found",
    "overloaded",
    "rate_limit",
    "server_error",
    "timeout",
];

/// May this failure be answered by moving to the next provider?
///
/// A rate limit and a timeout are their own answer: an adapter raises those
/// two only for a quota it hit or a stream that stopped producing, both of
/// which belong to the endpoint and not to the request. They also arrive
/// unclassified from a caller that raised them directly, and treating the type
/// as the verdict keeps that working.
///
/// Everything else is the adapters' catch-all, where a temporary refusal and a
/// policy refusal arrive as the same type. Only the attached verdict separates
/// them, so an unclassified one does not advance.
pub fn reason_permits_provider_advance(
    is_rate_limit_or_timeout: bool,
    classified_reason: &str,
) -> bool {
    if is_rate_limit_or_timeout {
        return true;
    }
    PROVIDER_ADVANCE_REASONS.contains(&classified_reason)
}

/// How long to wait before the `attempt`-th retry of a transient failure.
///
/// One-based. The delay doubles per attempt from the configured base and is
/// bounded by the configured ceiling. A server-stated wait takes precedence
/// where one was given — some endpoints pace their own refusals — but is
/// clamped by the same ceiling, so the worst case stays bounded. A zero base
/// with nothing stated retries at once.
pub fn transient_retry_backoff_seconds(
    rc: &RuntimeConstants,
    attempt: i64,
    retry_after_seconds: Option<f64>,
) -> f64 {
    let base = rc.llm_transient_error_retry_backoff_base_seconds;
    let ceiling = rc.llm_transient_error_retry_backoff_max_seconds;
    let mut delay = if base > 0.0 {
        base * 2.0_f64.powi((attempt - 1) as i32)
    } else {
        0.0
    };
    if let Some(stated) = retry_after_seconds
        && stated > 0.0
    {
        delay = delay.max(stated);
    }
    if ceiling > 0.0 {
        delay = delay.min(ceiling);
    }
    delay.max(0.0)
}

// ---------------------------------------------------------------------------
// what a reader sees
// ---------------------------------------------------------------------------

/// Where this content block belongs in the reader's prose stream.
///
/// A forward-only stream cannot see its own future. At the moment a text block
/// OPENS we genuinely do not know whether it will turn out to be the answer or
/// narration, because that is decided by whether a tool call follows — and no
/// signal available at open time predicts it. Shape does not: a person asking
/// about a config format gets an answer that looks exactly like a model
/// thinking aloud about one, so any content heuristic eats real answers.
///
/// So this does not guess. It reports facts that are already settled, and the
/// caller evaluates them twice — once when the block opens, once when it
/// closes.
///
/// `tool_interleaved` means a tool call that CONTINUES the run has already
/// started inside this same assistant message. That is proof by construction:
/// a non-terminal call must have its result fed back, so this message is
/// followed by at least one more, and no text sharing a message with such a
/// call can be the run's final prose.
///
/// `narration_prefix` means this block holds a leading run of process
/// narration that was cut off the answer following it — the one place the
/// runtime does read text. It is settled by the time it arrives: the caller
/// has measured the run, proved a substantial answer follows, and put that
/// answer in a block of its own. Nothing was removed; the two blocks
/// concatenate to the text the model wrote.
///
/// Reasoning is always collapsed: it is the model's thinking by definition and
/// never the reply, which is how the stored transcript projects it too.
///
/// Where the signal is absent or ambiguous the answer is public. The two
/// errors are not symmetric — a missed collapse shows one bubble too many,
/// while a false collapse takes the reply away entirely — so ambiguity
/// resolves to the visible side every time.
pub fn content_block_visibility(
    kind: ProviderDeltaKind,
    tool_interleaved: bool,
    narration_prefix: bool,
) -> BlockVisibility {
    if kind == ProviderDeltaKind::Thinking || tool_interleaved || narration_prefix {
        return BlockVisibility::Collapsed;
    }
    BlockVisibility::Public
}

/// Whether this run's assistant text may be split at its leading narration.
///
/// Two facts, both about the RUN rather than the text: the tenant switch, and
/// whether the run actually handed work to a subagent. The narration is a
/// delegating leader's habit, so a run that dispatched no subtask is left
/// exactly as it was.
pub fn answer_narration_split_active(rc: &RuntimeConstants, run_delegated: bool) -> bool {
    rc.delegated_answer_narration_split_enabled
        && rc.delegated_answer_narration_scan_chars > 0
        && run_delegated
}

/// Split `text` into leading narration and answer, once that is knowable.
///
/// `None` means "not yet" and can only come back for a block still being
/// streamed: either the run of narration may still grow, or it has settled but
/// not enough answer has arrived. The caller keeps buffering. Both waits are
/// bounded by the scan ceiling plus the answer floor, so the wire is never held
/// for more than a fixed number of characters.
///
/// An empty first half is the ordinary result: no narration, or not enough
/// answer behind it to be worth splitting. Nothing about the text changes.
pub fn settled_narration_split(
    rc: &RuntimeConstants,
    text: &str,
    complete: bool,
) -> Option<(String, String)> {
    let scan = usize::try_from(rc.delegated_answer_narration_scan_chars).unwrap_or(0);
    let span = leading_narration_span(text, scan, complete);
    if !span.settled {
        return None;
    }
    let whole = || Some((String::new(), text.to_string()));
    if !span.found() {
        return whole();
    }
    let length = text.chars().count();
    let floor = usize::try_from(rc.delegated_answer_narration_min_answer_chars).unwrap_or(0);
    if length.saturating_sub(span.length) < floor {
        // An answer that is narration and little else stays whole and visible.
        // Collapsing it would hand the reader an empty bubble, which is a
        // worse failure than the narration this exists to hide.
        return if complete { whole() } else { None };
    }
    let head: String = text.chars().take(span.length).collect();
    let tail: String = text.chars().skip(span.length).collect();
    Some((head, tail))
}

/// Build the stored text block or blocks for one assistant message's prose.
///
/// Mirrors exactly the split the live stream already made — it is handed the
/// stream's own cut point rather than re-deciding from the finished text, so a
/// message cannot render one way live and another way after a reload. The two
/// blocks concatenate to `text`, so the model's view of its own turn is
/// unchanged.
pub fn split_answer_text_blocks(text: &str, narration_prefix_chars: usize) -> Vec<ContentBlock> {
    let length = text.chars().count();
    if narration_prefix_chars > 0 && narration_prefix_chars < length {
        let head: String = text.chars().take(narration_prefix_chars).collect();
        let tail: String = text.chars().skip(narration_prefix_chars).collect();
        return vec![
            ContentBlock::Text {
                text: head,
                visibility: BlockVisibility::Collapsed,
            },
            ContentBlock::Text {
                text: tail,
                visibility: BlockVisibility::Public,
            },
        ];
    }
    vec![ContentBlock::Text {
        text: text.to_string(),
        visibility: BlockVisibility::Public,
    }]
}

/// Whether this tool call guarantees the run has another turn to come.
///
/// Read by the block-visibility signal, which needs "a tool call happened" to
/// mean "this message cannot hold the final prose". That holds for every
/// ordinary tool, whose result must go back to the model, but NOT for the
/// run's terminal tool: under the background terminal gate the model writes
/// its answer and calls the gate in the SAME message, and the gate call is
/// stripped from every reader-facing view, so treating it like any other tool
/// would collapse exactly the text the reader came for.
///
/// An unnamed call is treated as terminal — that is, as no proof — whenever
/// the run HAS a terminal tool: some providers withhold the name until the
/// arguments finish streaming, and by then the text block is long closed.
/// Losing a collapse on those providers is the cheap error. With no terminal
/// tool configured no call can be the terminal one, so an unnamed call is
/// proof like any other.
pub fn tool_call_continues_run(expected_terminal: Option<&str>, tool_name: Option<&str>) -> bool {
    let Some(expected) = expected_terminal else {
        return true;
    };
    matches!(tool_name, Some(name) if name != expected)
}

// ---------------------------------------------------------------------------
// naming the terminal tool
// ---------------------------------------------------------------------------

/// Strip the legacy namespace prefix from a tool name.
///
/// Mirrors the stripping the surfaces above do, so a terminal tool advertised
/// with the prefix still matches the configured name.
pub fn strip_tool_name_prefix(name: &str) -> &str {
    name.strip_prefix("tool:").unwrap_or(name)
}

/// Whether `name` is the configured terminal tool.
///
/// Matched against the per-tenant name, never a hardcoded one, and exactly
/// after the prefix is stripped — never as a prefix or a substring, so a tool
/// whose name merely begins with the terminal one is not mistaken for it.
pub fn is_terminal_tool_name(name: &str, terminal_tool: &str) -> bool {
    strip_tool_name_prefix(name) == terminal_tool
}

/// Whether this block is tool activity that is real work rather than the gate.
///
/// A call is real work unless it is the terminal tool. A result is real work
/// unless its named tool is the terminal one, or — where it carries no name —
/// unless it is flagged terminal: an unnamed successful terminal result is
/// still the gate, and an unnamed non-terminal one is visible work.
pub fn is_non_terminal_tool_activity(block: &ContentBlock, terminal_tool: &str) -> bool {
    match block {
        ContentBlock::ToolUse { name, .. } => !is_terminal_tool_name(name, terminal_tool),
        ContentBlock::ToolResult { metadata, .. } => {
            if let Some(Value::String(name)) = metadata.get("tool_name") {
                return !is_terminal_tool_name(name, terminal_tool);
            }
            metadata.get(TERMINAL_TOOL_METADATA_KEY) != Some(&Value::Bool(true))
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// telling the model a tool gave up
// ---------------------------------------------------------------------------

const FINALIZATION_REASON_MAX_LEN: usize = 64;

static FINALIZATION_REASON_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9 _.\-]*$").expect("reason token"));

/// A bounded reason suffix, or nothing when the reason is not safe to echo.
///
/// Only a non-empty string within the length bound that matches the
/// machine-token shape — letters, digits, and a few separators, with no
/// control characters, newlines or structural punctuation — is echoed into a
/// line the provider will see. Anything else is dropped from the visible line;
/// the unsanitised reason is still on the outcome and in the log.
pub fn safe_finalization_reason_suffix(reason: Option<&Value>) -> String {
    let Some(Value::String(reason)) = reason else {
        return String::new();
    };
    if reason.is_empty() || reason.chars().count() > FINALIZATION_REASON_MAX_LEN {
        return String::new();
    }
    if !FINALIZATION_REASON_TOKEN_RE.is_match(reason) {
        return String::new();
    }
    format!(" (reason: {reason})")
}

/// The tool-result content, with a finalize hint when the tool gave up.
///
/// A tool that exhausts its own retry budget says so in a structured error,
/// which the dispatcher forwards on the result's metadata — but the wire
/// serialiser carries only the role, the call id and the content, so that
/// signal never reaches the model. Rather than change the serialiser per
/// provider, the hint is put in the content itself, where it survives for
/// every one of them.
///
/// The wording deliberately says nothing about WHICH budget ran out. Two
/// producers reach this line — a transport retry giving up on a failing
/// dependency, and a delegation refused because the tree's work budget is
/// spent — and a sentence naming either one is a false statement about the
/// other. The reason token disambiguates, and the tool's own error text above
/// it carries the specifics.
///
/// Without that signal the content comes back exactly as it arrived.
pub fn tool_result_content_with_finalization_hint(
    content: &str,
    metadata: &IndexMap<String, Value>,
) -> String {
    let Some(Value::Object(structured_error)) =
        metadata.get(DISPATCH_STRUCTURED_ERROR_METADATA_KEY)
    else {
        return content.to_string();
    };
    if structured_error.get(STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY)
        != Some(&Value::Bool(true))
    {
        return content.to_string();
    }
    let suffix = safe_finalization_reason_suffix(structured_error.get(STRUCTURED_ERROR_REASON_KEY));
    let hint = format!(
        "[finalization-recommended] This tool gave up: a budget it depends on is exhausted{suffix}. Do NOT keep retrying the same call — finalize your answer now on the best evidence already gathered."
    );
    if content.is_empty() {
        return hint;
    }
    format!("{content}\n\n{hint}")
}

// ---------------------------------------------------------------------------
// what a run wrote, and whether the answer points at it
// ---------------------------------------------------------------------------

/// The two spellings a write call may name its target with.
pub const WRITE_PATH_ARG_NAMES: [&str; 2] = ["file_path", "path"];

/// The path and content length a write call carries, or nothing.
///
/// Reads the call's OWN arguments, which is where the content the run produced
/// actually is: a result reports bytes and outcomes, the arguments hold the
/// text. Nothing here goes looking on disk for it — there is no workspace and
/// no filesystem contract, and the transcript already answers the question.
///
/// Nothing comes back for anything that is not a write of textual content to a
/// named path: arguments that will not parse — they crossed a provider
/// boundary — a missing or empty body, or no resolvable path. A write whose
/// path cannot be read is dropped rather than guessed at, because the other
/// half of the test is "the answer names THIS file" and there is nothing to
/// name.
pub fn parse_write_call(arguments_json: &str) -> Option<(String, usize)> {
    let Ok(Value::Object(arguments)) = serde_json::from_str::<Value>(arguments_json) else {
        return None;
    };
    let Some(Value::String(content)) = arguments.get(CHUNKABLE_CONTENT_FIELD) else {
        return None;
    };
    if content.is_empty() {
        return None;
    }
    for key in WRITE_PATH_ARG_NAMES {
        if let Some(Value::String(value)) = arguments.get(key)
            && !value.trim().is_empty()
        {
            return Some((value.trim().to_string(), content.chars().count()));
        }
    }
    None
}

/// Whether `answer` refers the reader to `path`.
///
/// A plain containment test on the full path or on the bare filename, over
/// case-folded text with the separators normalised — the model writes the path
/// back in whatever form it likes, and every one of those forms contains one
/// of the two.
///
/// Deliberately permissive, because it is not the discriminating half of the
/// test: an answer that happens to contain a word that is also a filename
/// still has to be a small fraction of that file's content before anything
/// fires. What this rules out is the run that wrote a document and then
/// answered about something else entirely, where refusing the answer would be
/// refusing it for a file it never claimed to be reporting on.
pub fn answer_names_file(answer: &str, path: &str) -> bool {
    let haystack = answer.replace('\\', "/").to_lowercase();
    let mut needle = path.trim().replace('\\', "/");
    while needle.ends_with('/') {
        needle.pop();
    }
    while needle.starts_with("./") {
        needle = needle[2..].to_string();
    }
    let needle = needle.to_lowercase();
    if needle.is_empty() {
        return false;
    }
    if haystack.contains(&needle) {
        return true;
    }
    let basename = needle.rsplit('/').next().unwrap_or("");
    !basename.is_empty() && haystack.contains(basename)
}

// ---------------------------------------------------------------------------
// a call the output cap cut in half
// ---------------------------------------------------------------------------

/// The file-target arg names the write family accepts.
pub const WRITE_PATH_KEYS: [&str; 2] = ["path", "file_path"];

/// The placeholder a recovery message uses when the target cannot be read.
pub const TRUNCATED_CALL_DISPLAY_PLACEHOLDER: &str = "the target file";

/// The REAL file-target of a truncated mutation call, or nothing.
///
/// Never the display placeholder. Only a resolved path may be fed into the
/// convergence state: latching the placeholder would poison the active path so
/// a later real write to the actual file is ignored as off-path.
pub fn truncated_call_state_path(args: &IndexMap<String, Value>) -> Option<String> {
    for key in WRITE_PATH_KEYS {
        if let Some(Value::String(value)) = args.get(key)
            && !value.is_empty()
        {
            return Some(value.clone());
        }
    }
    None
}

/// The file-target to show the model, with a placeholder as the last resort.
///
/// The recovery message names the path so the model resumes the SAME file.
/// Even a truncated call usually keeps its target: the path is the first,
/// small field, and the cap cut the large body after it. The placeholder
/// covers the cut that landed before it.
pub fn truncated_call_path(args: &IndexMap<String, Value>) -> String {
    truncated_call_state_path(args)
        .unwrap_or_else(|| TRUNCATED_CALL_DISPLAY_PLACEHOLDER.to_string())
}

/// The ordered, de-duplicated paths of a batch of truncated calls.
pub fn truncated_call_paths(calls: &[IndexMap<String, Value>]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for args in calls {
        let path = truncated_call_path(args);
        if !seen.contains(&path) {
            seen.push(path);
        }
    }
    seen
}

/// The recoverable partial body of a truncated chunkable write.
///
/// By the time a call reaches here its arguments have been balanced and
/// parsed, so a body cut mid-string arrives as an already-valid, merely
/// early-terminated string. Empty when there is no body — the shape where the
/// cut landed before any of it — and the caller then steers a smaller first
/// chunk instead of writing an empty file. Only a valid partial is ever
/// returned; no corrupt content is dispatched.
pub fn salvage_truncated_content(args: &IndexMap<String, Value>) -> String {
    match args.get(CHUNKABLE_CONTENT_FIELD) {
        Some(Value::String(content)) if !content.is_empty() => content.clone(),
        _ => String::new(),
    }
}

/// Whether a truncated call is a chunkable file-content mutation.
///
/// The write-then-append-then-seal recovery only makes sense for a tool that
/// REQUIRES a body — the thing the cap cut — and either opts in or is one of
/// the two built-in writers. The call must also be missing that body, which is
/// the cut shape. This excludes a tool with no body at all, and a tenant tool
/// that merely declares a body field without opting in; such a call gets the
/// generic "re-issue with complete arguments" resume instead. An unknown tool
/// is treated as not content, which is the safe default.
pub fn is_content_mutation_truncation(
    tool_name: &str,
    args: &IndexMap<String, Value>,
    required: &[String],
    chunkable_flag: Option<bool>,
) -> bool {
    if args.contains_key(CHUNKABLE_CONTENT_FIELD) {
        return false;
    }
    is_chunkable_content_mutation(Some(tool_name), required, chunkable_flag)
}

/// The header budget for a repeat truncation before any chunk was written.
///
/// Divided by the configured step once per prior unproductive recovery prompt
/// for the path, floored at the configured minimum, which is itself clamped to
/// the base. No prior prompts means the full base — the first truncation. A
/// step of one, or a minimum equal to the base, yields a constant budget.
pub fn lowered_header_budget(rc: &RuntimeConstants, prior_prompts: i64) -> i64 {
    let base = rc.write_chunk_token_budget;
    let floor = std::cmp::min(rc.truncation_chunk_recovery_min_chunk_token_budget, base);
    let divisor = rc.truncation_chunk_recovery_repeat_budget_divisor;
    let mut budget = base;
    for _ in 0..std::cmp::max(0, prior_prompts) {
        if divisor > 1 {
            budget /= divisor;
        }
        if budget <= floor {
            return floor;
        }
    }
    std::cmp::max(budget, floor)
}

// ---------------------------------------------------------------------------
// the answer a terminal call carries
// ---------------------------------------------------------------------------

/// The free-text body every terminal tool carries.
pub const TERMINAL_ANSWER_MESSAGE_FIELD: &str = "message";

/// What a run says when a replacement answer is shorter than the one it had.
pub const TERMINAL_CANDIDATE_REVETO_FALLBACK: &str = "Your previous answer was withheld and this replacement is empty or much shorter than the answer you had already drafted. Do not shorten or drop your answer — re-send your full answer.";

/// The stripped terminal-answer body a call carries.
///
/// Universal over the terminal-answer contract: the required free-text body of
/// every terminal tool is the same generic field, whatever the tool is called.
/// Nothing here inspects a tenant-specific payload. Empty when the field is
/// absent or is not text.
pub fn terminal_candidate_message(args: &IndexMap<String, Value>) -> String {
    match args.get(TERMINAL_ANSWER_MESSAGE_FIELD) {
        Some(Value::String(message)) => message.trim().to_string(),
        _ => String::new(),
    }
}

/// A stable content hash of a preserved draft, for the record only.
pub fn terminal_candidate_hash(message: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(message.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

// ---------------------------------------------------------------------------
// metadata an operator may not forge
// ---------------------------------------------------------------------------

/// The namespace under which the run's helper bag reaches a tool.
pub const HELPERS_METADATA_KEY: &str = "protocore.helpers";
/// The authoritative call id a tool reads its own identity from.
pub const TOOL_CALL_ID_METADATA_KEY: &str = "tool_call_id";
/// Every runtime-internal control key begins with this.
pub const RUNTIME_INTERNAL_METADATA_PREFIX: &str = "protocore.";

/// Whether operator-supplied metadata may not set or shadow this key.
///
/// Covers the authoritative call id and every runtime-internal control key,
/// which includes the helper bag itself.
pub fn is_runtime_internal_metadata_key(key: &str) -> bool {
    key == TOOL_CALL_ID_METADATA_KEY || key.starts_with(RUNTIME_INTERNAL_METADATA_PREFIX)
}

/// Merge the run's own metadata envelope onto `metadata`, in place.
///
/// A runtime-internal key is skipped, so an envelope an operator can write
/// cannot shadow state the runtime is trusted on.
pub fn merge_run_metadata_into(
    metadata: &mut IndexMap<String, Value>,
    run_metadata: &IndexMap<String, Value>,
) {
    for (key, value) in run_metadata {
        if is_runtime_internal_metadata_key(key) {
            continue;
        }
        metadata.insert(key.clone(), value.clone());
    }
}

// ---------------------------------------------------------------------------
// telling the model a tool is gone
// ---------------------------------------------------------------------------

/// The corrective turn for a tool the breaker took away.
///
/// Frames the removal as a fact rather than a suggestion, and asks for an
/// answer from the conversation instead of another attempt, which is what
/// makes it converge.
pub fn circuit_breaker_corrective_text(tool_name: &str) -> String {
    format!(
        "The '{tool_name}' tool repeatedly failed with the same error and has been disabled for the rest of this run — do NOT call it again. Answer the user's request now using what you already know from this conversation; if you cannot, say so plainly and finish. | Инструмент '{tool_name}' многократно завершался одной и той же ошибкой и отключён до конца этого запуска — больше не вызывайте его. Ответьте на запрос пользователя сейчас, используя то, что уже известно из этого диалога; если это невозможно, прямо сообщите об этом и завершите работу."
    )
}

// ---------------------------------------------------------------------------
// the message list a provider is actually sent
// ---------------------------------------------------------------------------

/// Concatenate the system sections into one leading message.
///
/// Returns the messages unchanged when there are no sections, so no system
/// block appears unless there is something to put in it. The sections are
/// joined with a blank line so the prefix stays readable across the several
/// producers that contribute to it.
pub fn prepend_system_sections(sections: &[String], messages: &[Message]) -> Vec<Message> {
    if sections.is_empty() {
        return messages.to_vec();
    }
    let body = sections
        .iter()
        .filter(|section| !section.is_empty())
        .cloned()
        .collect::<Vec<String>>()
        .join("\n\n");
    if body.is_empty() {
        return messages.to_vec();
    }
    let mut out = Vec::with_capacity(messages.len() + 1);
    out.push(Message {
        role: MessageRole::System,
        content_blocks: vec![ContentBlock::text_block(body)],
        reasoning_content: None,
        created_at: utc_now(),
        metadata: IndexMap::new(),
    });
    out.extend_from_slice(messages);
    out
}

/// Return a pairing-valid, correctly ordered copy of `messages`.
///
/// The backstop at the wire boundary, run on the outbound list right before
/// the request is assembled and regardless of what else happened this turn. A
/// provider refuses the whole request when a call has no result, when a result
/// has no call, or when an id appears twice, and orphaning arrives from
/// several directions: a compaction that dropped one side, a resume from a
/// partial batch, an output cap, a teardown that appended a result out of
/// position.
///
/// Four repairs. A call with no result anywhere gets a synthetic failed one
/// immediately after the turn that made it. Every real result is emitted
/// directly after the turn carrying its call, in call order, because one wire
/// requires the result to be the immediately following turn and the other
/// tolerates either. A result with no call is dropped, along with any message
/// left empty by the repositioning. And only the first occurrence of each id
/// survives on both sides.
///
/// Pure: the input is not mutated, and an unchanged message is reused rather
/// than rebuilt.
pub fn repair_outbound_tool_pairing(messages: &[Message], placeholder: &str) -> Vec<Message> {
    // First pass: every call id, and the first real result seen for each one
    // wherever it currently sits, so the second pass can put it where it
    // belongs. A later duplicate result is dropped.
    let mut tool_use_ids: HashSet<String> = HashSet::new();
    let mut result_block_by_id: IndexMap<String, ContentBlock> = IndexMap::new();
    for message in messages {
        for block in &message.content_blocks {
            match block {
                ContentBlock::ToolUse { tool_call_id, .. } => {
                    tool_use_ids.insert(tool_call_id.clone());
                }
                ContentBlock::ToolResult { tool_call_id, .. } => {
                    if !result_block_by_id.contains_key(tool_call_id) {
                        result_block_by_id.insert(tool_call_id.clone(), block.clone());
                    }
                }
                _ => {}
            }
        }
    }

    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut seen_tool_use_ids: HashSet<String> = HashSet::new();
    let mut emitted_result_ids: HashSet<String> = HashSet::new();

    for message in messages {
        if message.role == MessageRole::Assistant {
            let mut new_blocks: Vec<ContentBlock> = Vec::new();
            let mut kept_tool_use_ids: Vec<String> = Vec::new();
            let mut changed = false;
            for block in &message.content_blocks {
                if let ContentBlock::ToolUse { tool_call_id, .. } = block {
                    if seen_tool_use_ids.contains(tool_call_id) {
                        changed = true;
                        continue;
                    }
                    seen_tool_use_ids.insert(tool_call_id.clone());
                    kept_tool_use_ids.push(tool_call_id.clone());
                }
                new_blocks.push(block.clone());
            }
            if changed {
                // A turn that was all duplicate calls is now empty — drop it,
                // because the surviving sibling already carries the id.
                if new_blocks.is_empty() {
                    continue;
                }
                let mut copy = message.clone();
                copy.content_blocks = new_blocks;
                out.push(copy);
            } else {
                out.push(message.clone());
            }
            for call_id in kept_tool_use_ids {
                if emitted_result_ids.contains(&call_id) {
                    continue;
                }
                let block =
                    result_block_by_id
                        .get(&call_id)
                        .cloned()
                        .unwrap_or(ContentBlock::ToolResult {
                            tool_call_id: call_id.clone(),
                            content: placeholder.to_string(),
                            is_error: true,
                            metadata: IndexMap::new(),
                        });
                out.push(Message {
                    role: MessageRole::Tool,
                    content_blocks: vec![block],
                    reasoning_content: None,
                    created_at: utc_now(),
                    metadata: IndexMap::new(),
                });
                emitted_result_ids.insert(call_id);
            }
            continue;
        }

        // Anything else: strip every result block. A real one was re-emitted
        // in position above, and an orphaned or duplicate one is dropped.
        let mut stripped: Vec<ContentBlock> = Vec::new();
        let mut changed = false;
        for block in &message.content_blocks {
            if matches!(block, ContentBlock::ToolResult { .. }) {
                changed = true;
                continue;
            }
            stripped.push(block.clone());
        }
        if !changed {
            out.push(message.clone());
            continue;
        }
        if stripped.is_empty() {
            continue;
        }
        let mut copy = message.clone();
        copy.content_blocks = stripped;
        out.push(copy);
    }
    out
}

/// Move every non-leading system message to the user role.
///
/// Several servers refuse a request whose message list carries a system
/// message anywhere but first. The genuine prefix always sits first and is
/// left alone; anything after it — historically a summary written by a
/// compaction, fixed at source since, though an older stored snapshot may
/// still bring one back — becomes a user-role copy with the same blocks and
/// metadata, so the flags a downstream reader recognises survive.
///
/// Pure, and an unchanged message is reused. Reports how many were converted,
/// so the caller can say so once per run.
pub fn normalize_outbound_system_messages(messages: &[Message]) -> (Vec<Message>, i64) {
    let mut converted = 0_i64;
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        if index != 0 && message.role == MessageRole::System {
            let mut copy = message.clone();
            copy.role = MessageRole::User;
            out.push(copy);
            converted += 1;
        } else {
            out.push(message.clone());
        }
    }
    (out, converted)
}

/// Insert a synthetic failed result for every call that has none.
///
/// Leaves a stored transcript that is pairing-valid AND ordered: the result
/// goes immediately after the turn carrying the orphan rather than at the end,
/// because a message already following the orphan would otherwise leave a pair
/// out of order that one wire refuses. So an interrupted run brought back on
/// another host does not replay a dangling call into a refusal.
///
/// Idempotent: a call already paired, by a real result or by an earlier
/// synthetic one anywhere in the transcript, is skipped, so running this on
/// every teardown path never inserts twice. Returns the rebuilt transcript and
/// how many were inserted; nothing was rebuilt when the count is zero.
pub fn synthesize_missing_tool_results(
    history: &[Message],
    error_content: &str,
) -> (Vec<Message>, i64) {
    let mut resolved_ids: HashSet<String> = HashSet::new();
    for message in history {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult { tool_call_id, .. } = block {
                resolved_ids.insert(tool_call_id.clone());
            }
        }
    }
    let mut rebuilt: Vec<Message> = Vec::with_capacity(history.len());
    let mut inserted = 0_i64;
    for message in history {
        rebuilt.push(message.clone());
        if message.role != MessageRole::Assistant {
            continue;
        }
        for block in &message.content_blocks {
            let ContentBlock::ToolUse { tool_call_id, .. } = block else {
                continue;
            };
            if resolved_ids.contains(tool_call_id) {
                continue;
            }
            resolved_ids.insert(tool_call_id.clone());
            rebuilt.push(Message {
                role: MessageRole::Tool,
                content_blocks: vec![ContentBlock::ToolResult {
                    tool_call_id: tool_call_id.clone(),
                    content: error_content.to_string(),
                    is_error: true,
                    metadata: IndexMap::new(),
                }],
                reasoning_content: None,
                created_at: utc_now(),
                metadata: IndexMap::new(),
            });
            inserted += 1;
        }
    }
    if inserted == 0 {
        return (history.to_vec(), 0);
    }
    (rebuilt, inserted)
}

/// The skill trigger a user-authored message may carry.
pub static COMMAND_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<command-name>([^<\s][^<]*?)</command-name>").expect("command name")
});

/// Every skill name a text triggers, in the order it names them.
pub fn triggered_command_names(text: &str) -> Vec<String> {
    COMMAND_NAME_PATTERN
        .captures_iter(text)
        .filter_map(|caps| caps.get(1).map(|m| m.as_str().to_string()))
        .collect()
}

// ---------------------------------------------------------------------------
// which turns belong to this run
// ---------------------------------------------------------------------------

/// Whether this message belongs to THIS run.
///
/// The transcript also holds prior-run turns the host seeded into it: earlier
/// runs of the same session, prepended verbatim — their prose, their calls and
/// their results alike. Nothing else distinguishes them, because a message
/// carries no run id, so the seed tag IS the run boundary.
///
/// A question scoped to the run — did this run answer, did it write its
/// deliverable, did it satisfy this obligation — draws its messages through
/// here rather than from the whole transcript. The ordering is the point: a
/// foreign turn is not in the sequence such a helper walks, so it is not
/// something the helper can reach and then have to rule out. Testing where a
/// turn came from after the fact fails open on whatever the test forgot;
/// drawing from a scoped sequence fails closed.
///
/// A whole-transcript question does NOT belong here. Wire pairing, prompt
/// assembly, token accounting and compaction are all about what goes to the
/// provider, which is the whole of the transcript by definition.
pub fn is_this_run_message(message: &Message) -> bool {
    message.metadata.get(SESSION_HISTORY_SEED_METADATA_KEY) != Some(&Value::Bool(true))
}

/// Whether this turn carries THIS run's model's own words.
///
/// Two kinds of assistant turn sit in a transcript that the model did not say
/// here, and both are indistinguishable from a real answer once their text has
/// been read out: a turn seeded from an earlier run of the session, and the
/// runtime's own recovery scaffolding. The run half of the exclusion is
/// [`is_this_run_message`]; this narrows it to the model's own words rather
/// than restating it, so exactly one place knows where a run begins.
pub fn is_this_run_model_turn(message: &Message) -> bool {
    is_this_run_message(message)
        && message.role == MessageRole::Assistant
        && !truthy(message.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY))
        && message.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY) != Some(&Value::Bool(true))
}

/// Whether a metadata flag reads as set the way the reference reads it.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// Whether THIS run has already produced a substantive visible answer.
///
/// Any assistant text with something in it, among the run's own model turns —
/// so neither a seeded earlier answer nor the runtime's own placeholder can
/// make an unanswered run look answered. Distinct from the prose-after-work
/// question, which additionally requires the prose to follow the latest real
/// work and to clear a length floor: this asks only whether there is ANY real
/// visible answer in the run yet.
pub fn run_has_final_answer<'a>(model_turns: impl Iterator<Item = &'a Message>) -> bool {
    for message in model_turns {
        for block in &message.content_blocks {
            if let ContentBlock::Text { text, .. } = block
                && !text.trim().is_empty()
            {
                return true;
            }
        }
    }
    false
}

/// Whether the run already has substantive prose AFTER its latest real work.
///
/// A typed-terminal run often looks like a call, its result, the prose answer,
/// then the terminal gate and its result. In that shape the prose IS the
/// answer and the terminal payload is only the gate. A run whose visible prose
/// all came BEFORE the latest real work — or which has no substantive prose at
/// all — answers false, because that prose was progress narration rather than
/// the report on it, and the prose gate should fire.
///
/// A floor of zero means any non-empty visible prose counts, so at least one
/// character is always required.
pub fn has_visible_assistant_prose_after_work(
    history: &[Message],
    terminal_tool: &str,
    min_chars: i64,
) -> bool {
    let mut last_work_pos: i64 = -1;
    let mut latest_prose_pos: i64 = -1;
    let mut pos: i64 = 0;
    let floor = std::cmp::max(1, min_chars) as usize;
    for message in history.iter().filter(|m| is_this_run_message(m)) {
        let partial = message.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY)
            == Some(&Value::Bool(true));
        for block in &message.content_blocks {
            if is_non_terminal_tool_activity(block, terminal_tool) {
                last_work_pos = pos;
            }
            if message.role == MessageRole::Assistant
                && !partial
                && let ContentBlock::Text { text, .. } = block
                && text.trim().chars().count() >= floor
            {
                latest_prose_pos = pos;
            }
            pos += 1;
        }
    }
    latest_prose_pos > last_work_pos
}

/// The visible prose this run delivered as its answer, joined.
///
/// The same window the prose-after-work question uses — every visible
/// assistant text block after the run's latest real work — read for its
/// content rather than tested against a floor. Sharing the definition matters:
/// prose emitted BEFORE the last real work has already been ruled progress
/// narration, and a second, wider reading of "what the reader got" would let
/// that narration pay for a reply that says nothing.
///
/// The runtime's own synthesised turns are its words rather than delivered
/// content and are left out, but their tool activity is still work: a
/// synthetic write moves the window forward like any other.
pub fn visible_answer_after_work(history: &[Message], terminal_tool: &str) -> String {
    let mut answer_parts: Vec<String> = Vec::new();
    for message in history.iter().filter(|m| is_this_run_message(m)) {
        let scaffolding = truthy(message.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY));
        let partial = message.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY)
            == Some(&Value::Bool(true));
        for block in &message.content_blocks {
            if is_non_terminal_tool_activity(block, terminal_tool) {
                // Work landed — everything said before it was narration about
                // work in progress, not the report on it.
                answer_parts.clear();
                continue;
            }
            if message.role == MessageRole::Assistant
                && !scaffolding
                && !partial
                && let ContentBlock::Text { text, .. } = block
                && !text.trim().is_empty()
            {
                answer_parts.push(text.trim().to_string());
            }
        }
    }
    answer_parts.join("\n")
}

/// The tool whose call carries `tool_call_id`, searching from the newest turn.
pub fn tool_name_for_call_id(history: &[Message], tool_call_id: &str) -> Option<String> {
    for message in history.iter().rev() {
        for block in message.content_blocks.iter().rev() {
            if let ContentBlock::ToolUse {
                tool_call_id: id,
                name,
                ..
            } = block
                && id == tool_call_id
            {
                return Some(name.clone());
            }
        }
    }
    None
}

/// Whether the transcript already carries a result for this call.
pub fn history_has_tool_result(history: &[Message], tool_call_id: &str) -> bool {
    history.iter().any(|message| {
        message.content_blocks.iter().any(|block| {
            matches!(block, ContentBlock::ToolResult { tool_call_id: id, .. } if id == tool_call_id)
        })
    })
}

/// Whether THIS run has a successful terminal tool result.
///
/// A result flagged terminal satisfies every tenant, because a
/// message-carrying terminal backend sets that flag on success. Where a
/// terminal tool is declared, the originating call's name must match it too,
/// so a tenant cannot mistake a foreign tool's flag for its own finalisation:
/// the run is only answered through the tool it declared.
///
/// The scoping to this run is load-bearing rather than tidy. This is the "the
/// run is already answered" arm of every gate that exists to stop a run ending
/// unanswered. Read over the whole session transcript it answers true for a
/// run that has done nothing, because an EARLIER run answered through the
/// terminal tool and that turn was seeded into this one. Every one of those
/// gates then declines to fire and the run ends with no answer at all,
/// silently, in a state that says it completed.
pub fn history_has_terminal_tool_result(
    history: &[Message],
    expected_terminal: Option<&str>,
) -> bool {
    for message in history.iter().filter(|m| is_this_run_message(m)).rev() {
        for block in message.content_blocks.iter().rev() {
            let ContentBlock::ToolResult {
                tool_call_id,
                is_error,
                metadata,
                ..
            } = block
            else {
                continue;
            };
            if *is_error || metadata.get(TERMINAL_TOOL_METADATA_KEY) != Some(&Value::Bool(true)) {
                continue;
            }
            let Some(expected) = expected_terminal else {
                return true;
            };
            if tool_name_for_call_id(history, tool_call_id).as_deref() == Some(expected) {
                return true;
            }
        }
    }
    false
}

/// Whether the result just appended for this call is a terminal one.
///
/// Where a terminal tool is declared, a flagged successful result counts only
/// if the originating call's name matches it — the same guard the run-scoped
/// question applies, so the two stay consistent and a non-declared tool
/// returning terminal metadata can never end a run as answered. With no
/// terminal tool declared, any flagged successful result counts.
pub fn history_tool_result_is_terminal(
    history: &[Message],
    tool_call_id: &str,
    expected_terminal: Option<&str>,
) -> bool {
    for message in history.iter().rev() {
        for block in message.content_blocks.iter().rev() {
            let ContentBlock::ToolResult {
                tool_call_id: id,
                is_error,
                metadata,
                ..
            } = block
            else {
                continue;
            };
            if id != tool_call_id {
                continue;
            }
            if *is_error || metadata.get(TERMINAL_TOOL_METADATA_KEY) != Some(&Value::Bool(true)) {
                return false;
            }
            let Some(expected) = expected_terminal else {
                return true;
            };
            return tool_name_for_call_id(history, tool_call_id).as_deref() == Some(expected);
        }
    }
    false
}

/// What the model reads when the wind-down refuses a non-terminal call.
///
/// Names BOTH the blocked tool and the tool it should be calling, so the model
/// gets an instruction rather than a silent drop. The guard only fires once a
/// terminal tool resolves, so the name is normally present; the fallback keeps
/// the sentence well-formed if it is not.
pub fn terminal_only_error_message(terminal_tool: Option<&str>, blocked_tool_name: &str) -> String {
    let named = terminal_tool.unwrap_or("the configured terminal tool");
    format!(
        "tool '{blocked_tool_name}' execution blocked: [terminal-only mode: deadline reached — call {named} now with your best-evidence answer]"
    )
}

/// The names a terminal tool may carry the reader's answer under.
pub const TERMINAL_TOOL_ANSWER_ARG_NAMES: [&str; 3] = ["message", "answer", "text"];

/// The per-run ledger of references a run has actually observed.
pub const OBSERVED_REF_LEDGER_HELPER_KEY: &str = "terminal_answer_observed_refs";
/// The per-run ledger of paths whose bodies a run actually read.
pub const CONTENT_READ_LEDGER_HELPER_KEY: &str = "terminal_answer_content_read_refs";
/// What the record says when the observed ledger cannot be seen from here.
pub const HEARTBEAT_OBSERVED_UNAVAILABLE: i64 = -1;

/// The canonical slot a terminal answer cites its references in.
pub const TERMINAL_ANSWER_REFS_KEY: &str = "refs";
/// The spelling an older caller used for the same slot.
pub const TERMINAL_ANSWER_REFS_LEGACY_ALIAS: &str = "sources";

/// How many references an un-submitted terminal call cites.
///
/// Reads the canonical slot, falling back to the older spelling only when the
/// canonical one is absent or empty, and counts the entries that are actually
/// text. Any other shape counts as none. Used for the record only.
pub fn count_terminal_answer_cited_refs(args: &IndexMap<String, Value>) -> i64 {
    for key in [TERMINAL_ANSWER_REFS_KEY, TERMINAL_ANSWER_REFS_LEGACY_ALIAS] {
        let Some(Value::Array(items)) = args.get(key) else {
            continue;
        };
        let count = items
            .iter()
            .filter(|item| matches!(item, Value::String(text) if !text.trim().is_empty()))
            .count() as i64;
        if count > 0 {
            return count;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// which calls may run beside each other
// ---------------------------------------------------------------------------

/// How a hook's `$regex` on the tool name is answered.
///
/// The reference answers `re.compile(f"^(?:{pattern})$").match(name)`, and a
/// pattern that `re.compile` refuses with `re.error` matches nothing. Only
/// Python's `re` gives that answer exactly, so a host that has it hands it in
/// (the PyO3 layer does, through [`hook_matchers_could_match_tool_with`]); a
/// Rust host without Python uses [`EngineToolNamePatterns`], which can only
/// approximate it.
///
/// What the caller relies on is the direction of any error. An
/// implementation may answer `Ok(true)` where the reference answers "no
/// match" — that only keeps a call out of a parallel batch — but must never
/// answer `Ok(false)` where the reference matches, because a call a hook
/// could gate would then run beside others and its approval be skipped.
/// One that cannot be sure of the reference's answer for a pattern answers
/// `Ok(true)`, as [`EngineToolNamePatterns`] does for every pattern it does
/// not read the way `re` does, including some `re` refuses to compile.
pub trait ToolNamePatterns {
    /// What stops an answer: the reference raises it out of the predicate,
    /// and [`hook_matchers_could_match_tool_with`] raises it from there.
    type Error;

    /// Whether `name` matches `pattern` the way the reference matches it.
    /// The reference answers `false` for a pattern `re` refuses to compile;
    /// an implementation that answers exactly gives `Ok(false)` there, one
    /// that cannot tell may give `Ok(true)`. `Ok(false)` is only allowed
    /// where the reference does not match.
    fn tool_name_matches(&self, pattern: &str, name: &str) -> Result<bool, Self::Error>;
}

/// How many compiled `$regex` patterns are kept before the cache starts over.
const HOOK_PATTERN_CACHE_LIMIT: usize = 512;
/// The longest `$regex`, in bytes, the engine here is asked to compile. A
/// tool-name pattern is a short line; anything longer answers "could match"
/// rather than spend compile time and memory on it.
const HOOK_PATTERN_MAX_LEN: usize = 4096;
/// How many backtracking steps one match may take before the engine gives up
/// (and the answer is "could match").
const HOOK_PATTERN_BACKTRACK_LIMIT: usize = 100_000;
/// The compiled size, in bytes, each part the engine hands to the `regex`
/// crate may reach, and the lazy DFA cache each may use.
const HOOK_PATTERN_DELEGATE_SIZE_LIMIT: usize = 1 << 20;
const HOOK_PATTERN_DFA_SIZE_LIMIT: usize = 1 << 20;
/// The most instructions the backtracking program may hold.
const HOOK_PATTERN_MAX_PROG_SIZE: usize = 100_000;

/// The answer without Python: `fancy_regex`, conservative where it cannot
/// stand in for `re`.
///
/// `fancy_regex` does not read every pattern the way `re` does — it compiles
/// some that `re` refuses and refuses some that `re` compiles, and a few
/// constructs mean something else in each. So this is not the reference's
/// answer, only the closest one available without Python:
///
/// - a pattern the engine compiles is matched with the reference's wrapper,
///   `^(?:pattern)$` anchored at the start of the name, `$` passing one
///   trailing newline as `re`'s does;
/// - a pattern that uses a construct the two read differently (see
///   [`could_read_differently`]), one the engine does not compile, one longer
///   than [`HOOK_PATTERN_MAX_LEN`], or a match the engine abandons at its
///   limits answers "could match", which keeps the call on the path that
///   honours an approval.
///
/// Compiling never panics and is bounded: the engine's own nesting limit, the
/// size limits of the parts it delegates and of its program, and the length
/// limit here.
#[derive(Debug, Clone, Copy, Default)]
pub struct EngineToolNamePatterns;

static HOOK_PATTERN_CACHE: LazyLock<Mutex<HashMap<String, Option<Arc<fancy_regex::Regex>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl EngineToolNamePatterns {
    /// The compiled pattern, once per pattern; `None` when the engine does
    /// not compile it.
    fn compiled(pattern: &str) -> Option<Arc<fancy_regex::Regex>> {
        let mut cache = HOOK_PATTERN_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(found) = cache.get(pattern) {
            return found.clone();
        }
        if cache.len() >= HOOK_PATTERN_CACHE_LIMIT {
            cache.clear();
        }
        let compiled = fancy_regex::RegexBuilder::new(&format!(r"\A(?:{pattern})(?=\n?\z)"))
            .backtrack_limit(HOOK_PATTERN_BACKTRACK_LIMIT)
            .delegate_size_limit(HOOK_PATTERN_DELEGATE_SIZE_LIMIT)
            .delegate_dfa_size_limit(HOOK_PATTERN_DFA_SIZE_LIMIT)
            .max_prog_size(HOOK_PATTERN_MAX_PROG_SIZE)
            .build()
            .ok()
            .map(Arc::new);
        cache.insert(pattern.to_string(), compiled.clone());
        compiled
    }
}

/// Whether a pattern uses a construct that `re` and `fancy_regex` both
/// compile but read differently, so the engine's "no match" would not be the
/// reference's.
///
/// A single pass over the text, no parsing: any escape outside the short
/// list both engines read alike (see [`escape_reads_alike`]), so that an
/// escape the engine gives a meaning `re` does not (`\<` and `\>` are word
/// boundaries there and plain characters in `re`) — or a meaning a later
/// engine release adds — counts as differing; a `$` outside a class, which
/// `re` lets match before a trailing newline; inline flags (`(?i`, `(?a`,
/// …), which change case folding and class tables; a conditional group
/// (`(?(`); and inside a class a nested `[` or a doubled `&`, `~` or `-`,
/// which the engine reads as set operations and `re` as plain characters.
/// It errs towards "differs": a false alarm only costs a call its place in a
/// parallel batch.
fn could_read_differently(pattern: &str) -> bool {
    let chars: Vec<char> = pattern.chars().collect();
    let mut in_class = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            match escape_reads_alike(&chars[i + 1..]) {
                Some(len) => {
                    i += 1 + len;
                    continue;
                }
                None => return true,
            }
        }
        if in_class {
            match c {
                ']' => in_class = false,
                '[' => return true,
                '&' | '~' | '-' if chars.get(i + 1) == Some(&c) => return true,
                _ => {}
            }
            i += 1;
            continue;
        }
        match c {
            '[' => {
                in_class = true;
                // `re` reads `]` straight after `[` or `[^` as a character.
                if chars.get(i + 1) == Some(&'^') {
                    i += 1;
                }
                if chars.get(i + 1) == Some(&']') {
                    i += 1;
                }
            }
            '$' => return true,
            '(' if chars.get(i + 1) == Some(&'?') => {
                if matches!(
                    chars.get(i + 2),
                    Some('(' | 'a' | 'i' | 'L' | 'm' | 's' | 'u' | 'x' | 't' | '-')
                ) {
                    return true;
                }
                // A named backreference: `re` and the engine disagree on what
                // a group repeated by `+` holds after its last, empty pass.
                if chars.get(i + 2) == Some(&'P') && chars.get(i + 3) == Some(&'=') {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// The length of the escape that starts with `rest` (the text after a
/// backslash) when `re` and `fancy_regex` read it as the same character,
/// inside a class and out; `None` for any other escape.
///
/// The list is closed on purpose: an escape not on it is taken to differ.
/// - ASCII punctuation and a space are the character itself in both, except
///   `<` and `>`, which the engine reads as word boundaries;
/// - `\a` `\f` `\n` `\r` `\t` `\v` are the same control characters in both;
/// - `\xHH` below `\x80`, `\uHHHH` and `\UHHHHHHHH` name the same code point
///   in both (above `\x7f` the engine may read `\xHH` as a byte, and a code
///   point the engine refuses leaves the pattern uncompiled, which answers
///   "could match" anyway).
///
/// Everything else — letters with a class, boundary or meaning in only one
/// engine, every digit (a backreference reads a different value when its
/// group was repeated by `+`: `re` records the last, empty pass and the
/// engine keeps the previous one; octal escapes follow different rules too),
/// anything outside ASCII — is not on the list.
fn escape_reads_alike(rest: &[char]) -> Option<usize> {
    let hex = |count: usize| {
        rest.get(1..=count)
            .is_some_and(|digits| digits.iter().all(char::is_ascii_hexdigit))
    };
    match *rest.first()? {
        '<' | '>' => None,
        c if c.is_ascii_punctuation() || c == ' ' => Some(1),
        'a' | 'f' | 'n' | 'r' | 't' | 'v' => Some(1),
        'x' if hex(2) && matches!(rest[1], '0'..='7') => Some(3),
        'u' if hex(4) => Some(5),
        'U' if hex(8) => Some(9),
        _ => None,
    }
}

impl ToolNamePatterns for EngineToolNamePatterns {
    type Error = std::convert::Infallible;

    fn tool_name_matches(&self, pattern: &str, name: &str) -> Result<bool, Self::Error> {
        if pattern.len() > HOOK_PATTERN_MAX_LEN || could_read_differently(pattern) {
            return Ok(true);
        }
        let Some(compiled) = Self::compiled(pattern) else {
            return Ok(true);
        };
        // A pattern may close the wrapper's group (`a)|(b`), which leaves the
        // later branches unanchored; `re.match` still matches only at the
        // start, so a match counts only where it starts there.
        Ok(match compiled.find(name) {
            Ok(found) => found.is_some_and(|found| found.start() == 0),
            Err(_) => true,
        })
    }
}

/// Whether these matchers could match a payload naming this tool, with
/// `$regex` answered by the engine here ([`EngineToolNamePatterns`]).
pub fn hook_matchers_could_match_tool(matchers: &IndexMap<String, Value>, tool_name: &str) -> bool {
    match hook_matchers_could_match_tool_with(matchers, tool_name, &EngineToolNamePatterns) {
        Ok(answer) => answer,
        Err(never) => match never {},
    }
}

/// Whether these matchers could match a payload naming this tool.
///
/// Mirrors the subset a host's matcher applies to the tool-name field alone,
/// and is deliberately conservative: where a matcher references any other
/// field there is no way to know without running the dispatcher whether the
/// payload would match, so it counts as "could". That keeps the set of calls
/// allowed to run beside each other strictly smaller under ambiguity, which is
/// the right side to err on — a call a hook could have marked as needing
/// approval must stay on the path that honours the approval, or a batch of
/// them leaks several pending approvals from one turn.
///
/// No matchers at all matches everything, so it could match too. An operator
/// this does not know counts as "could" for the same reason. `$regex` is
/// answered by `patterns`, and what it raises is raised from here.
pub fn hook_matchers_could_match_tool_with<P: ToolNamePatterns + ?Sized>(
    matchers: &IndexMap<String, Value>,
    tool_name: &str,
    patterns: &P,
) -> Result<bool, P::Error> {
    if matchers.is_empty() {
        return Ok(true);
    }
    for (key, spec) in matchers {
        if key != "tool_name" {
            return Ok(true);
        }
        let Value::Object(operators) = spec else {
            // The scalar shorthand for an equality test.
            if !matches!(spec, Value::String(expected) if expected == tool_name) {
                return Ok(false);
            }
            continue;
        };
        for (operator, expected) in operators {
            match operator.as_str() {
                "$eq" => {
                    if !matches!(expected, Value::String(text) if text == tool_name) {
                        return Ok(false);
                    }
                }
                "$ne" => {
                    if matches!(expected, Value::String(text) if text == tool_name) {
                        return Ok(false);
                    }
                }
                "$in" => {
                    let Value::Array(items) = expected else {
                        return Ok(false);
                    };
                    if !items
                        .iter()
                        .any(|item| matches!(item, Value::String(text) if text == tool_name))
                    {
                        return Ok(false);
                    }
                }
                "$nin" => {
                    if let Value::Array(items) = expected
                        && items
                            .iter()
                            .any(|item| matches!(item, Value::String(text) if text == tool_name))
                    {
                        return Ok(false);
                    }
                }
                "$exists" => {
                    // A tool name is always present on the payload this asks
                    // about, so only a demand for its absence can fail.
                    if !truthy(Some(expected)) {
                        return Ok(false);
                    }
                }
                "$regex" => {
                    let Value::String(pattern) = expected else {
                        return Ok(false);
                    };
                    if !patterns.tool_name_matches(pattern, tool_name)? {
                        return Ok(false);
                    }
                }
                // An operator this does not know — conservatively, it could.
                _ => return Ok(true),
            }
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// the answer against what the run produced
// ---------------------------------------------------------------------------

/// The characters of content THIS run wrote, gathered per target file.
///
/// A write counts only once its result landed without error: a rejected one
/// produced nothing, and treating it as a deliverable would let a failed run
/// demand a longer answer about a file that does not exist.
///
/// Per PATH rather than per call, because a chunked deliverable arrives as one
/// write followed by several appends and what the run produced is their sum.
/// Two different files stay two entries — a run that wrote a long report and a
/// short scratch note produced one document, not one slightly longer one, and
/// the question is asked of each separately.
///
/// The runtime's own synthesised writes are NOT excluded: a salvage write puts
/// real content in the file whoever emitted the call.
pub fn run_written_content_by_path(
    history: &[Message],
    write_names: &[String],
) -> IndexMap<String, i64> {
    let mut written: IndexMap<String, i64> = IndexMap::new();
    if write_names.is_empty() {
        return written;
    }
    let mut attempted: IndexMap<String, (String, usize)> = IndexMap::new();
    let mut landed: HashSet<String> = HashSet::new();
    for message in history.iter().filter(|m| is_this_run_message(m)) {
        for block in &message.content_blocks {
            match block {
                ContentBlock::ToolUse {
                    tool_call_id,
                    name,
                    arguments_json,
                } => {
                    if !write_names
                        .iter()
                        .any(|wanted| wanted == strip_tool_name_prefix(name))
                    {
                        continue;
                    }
                    if let Some(parsed) = parse_write_call(arguments_json) {
                        attempted.insert(tool_call_id.clone(), parsed);
                    }
                }
                ContentBlock::ToolResult {
                    tool_call_id,
                    is_error,
                    ..
                } => {
                    if !is_error {
                        landed.insert(tool_call_id.clone());
                    }
                }
                _ => {}
            }
        }
    }
    for (call_id, (path, content_chars)) in attempted {
        if !landed.contains(&call_id) {
            continue;
        }
        *written.entry(path).or_insert(0) += content_chars as i64;
    }
    written
}

/// The file this run's answer merely points at, and by how much.
///
/// The failure a length floor cannot see. A run asked for an article writes it
/// into a file and reports back where it went, with a paragraph about its
/// structure. That reply clears any floor an operator would set, so the
/// substantive-answer machinery never fires and the run scores as a success —
/// and for a reader who can open the workspace it IS one. For a reader who
/// cannot, it is an empty reply about a file they will never see.
///
/// So the question is not how long the answer is but how it compares to what
/// the run produced: a reply that names a file this run wrote and carries a
/// small fraction of what went into it is a filing notice, whatever its
/// absolute length. Both quantities are already in the transcript — the write
/// call's arguments hold the content and the assistant text holds the answer.
///
/// Nothing fires unless the deployment says the workspace is hidden — where a
/// reader can open it a path IS an answer, and that is the default, so no
/// deployment inherits this by upgrading — both bounds are live, some single
/// file received enough content to be a deliverable, the answer names that
/// file, and the answer is smaller than the allowed fraction of it. The
/// largest qualifying file is reported, so what is named is the deliverable
/// rather than whichever entry came first.
///
/// What this deliberately lets through: a real summary that also says where
/// the file lives, an answer that carries the content and wrote it too, and a
/// run that wrote nothing substantial however terse its reply. The reader who
/// asked for a file still gets the file — nothing here touches the write, only
/// the claim that mentioning it was an answer.
pub fn pointer_answer_evidence(
    history: &[Message],
    rc: &RuntimeConstants,
    terminal_tool: &str,
) -> Option<(String, i64, i64)> {
    if rc.workspace_visible_to_user {
        return None;
    }
    let max_fraction = rc.finalize_prose_gate_pointer_max_answer_fraction;
    let min_written = rc.finalize_prose_gate_pointer_min_written_chars;
    if max_fraction <= 0.0 || min_written <= 0 {
        return None;
    }
    let written =
        run_written_content_by_path(history, &rc.terminal_tool_nudge_file_write_tool_names);
    if written.is_empty() {
        return None;
    }
    let answer = visible_answer_after_work(history, terminal_tool);
    if answer.is_empty() {
        return None;
    }
    let answer_chars = answer.chars().count() as i64;
    let mut evidence: Option<(String, i64, i64)> = None;
    for (path, written_chars) in &written {
        if *written_chars < min_written {
            continue;
        }
        if answer_chars as f64 >= max_fraction * *written_chars as f64 {
            continue;
        }
        if !answer_names_file(&answer, path) {
            continue;
        }
        if evidence
            .as_ref()
            .map(|held| *written_chars > held.2)
            .unwrap_or(true)
        {
            evidence = Some((path.clone(), answer_chars, *written_chars));
        }
    }
    evidence
}

/// The body of the nudge toward the run's terminal tool.
///
/// The configured text when there is one, with the tool's live name
/// substituted so a tenant never hard-codes it, and otherwise a generic one.
///
/// The generic wording is framed as an internal control note on purpose. A
/// weak model in a confused state used to paraphrase a second-person
/// imperative straight into its visible answer; a note that is self-evidently
/// not answer prose is harmless when echoed, and describing the run's state in
/// the third person removes the imperative that attracted the echo — while
/// keeping the same trigger, which is to finish by calling the tool.
///
/// Where the run owes a written deliverable it has not produced, the body is
/// prefixed with the write-first steer, so a model that narrated writing a
/// file and called nothing is pointed at the write tool rather than only at
/// the terminal one.
pub fn resolved_terminal_tool_nudge_text(
    rc: &RuntimeConstants,
    terminal_tool: Option<&str>,
    has_file_write_result: bool,
) -> String {
    let tool_name = terminal_tool.unwrap_or("the configured terminal tool");
    let body = if rc.terminal_tool_nudge_text.is_empty() {
        format!(
            "[internal control — not part of the reply] The run is ending and the {tool_name} tool has not been called yet. Finish now by calling {tool_name} with the best supported answer already prepared; the answer text belongs in the reply itself, not in this note."
        )
    } else {
        rc.terminal_tool_nudge_text
            .replace("{terminal_tool}", tool_name)
    };
    if rc.terminal_tool_nudge_write_first_enabled
        && !rc.terminal_tool_nudge_write_first_text.is_empty()
        && !has_file_write_result
    {
        return format!("{}\n\n{body}", rc.terminal_tool_nudge_write_first_text);
    }
    body
}

/// The output budget the final turn is guaranteed.
///
/// On the genuine final turn — the nudge has fired, or the deadline backstop
/// has — the per-message budget is floored at the configured reserve, so the
/// model has room to write its answer instead of being starved by whatever the
/// safety band subtracted. The floor is bounded by the pre-band cap, so it can
/// only reclaim tokens the band removed and can never raise the global cap. A
/// reserve of zero makes it a no-op.
pub fn apply_terminal_synthesis_output_reserve(
    rc: &RuntimeConstants,
    max_output_tokens: i64,
    output_cap: i64,
    final_turn: bool,
) -> i64 {
    let reserve = rc.terminal_synthesis_output_reserve_tokens;
    if reserve <= 0 || !final_turn {
        return max_output_tokens;
    }
    std::cmp::max(max_output_tokens, std::cmp::min(reserve, output_cap))
}

/// The real paths a run banked, for a backstop answer to cite.
///
/// The files whose bodies the run actually read come first, and paths it only
/// observed are added as a fallback so a run that listed but never opened
/// anything still cites something real. Sorted, so a transcript is stable.
/// Nothing is ever invented here: an absent ledger yields nothing and the
/// backstop answers without references.
pub fn observed_ref_refs(content_read: &[String], path_observed: &[String]) -> Vec<String> {
    let mut out: HashSet<&str> = HashSet::new();
    for name in content_read.iter().chain(path_observed.iter()) {
        if !name.trim().is_empty() {
            out.insert(name.as_str());
        }
    }
    let mut sorted: Vec<String> = out.into_iter().map(str::to_string).collect();
    sorted.sort();
    sorted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc() -> RuntimeConstants {
        RuntimeConstants::default()
    }

    fn args(pairs: Vec<(&str, Value)>) -> IndexMap<String, Value> {
        pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    fn message(role: MessageRole, blocks: Vec<ContentBlock>) -> Message {
        Message {
            role,
            content_blocks: blocks,
            reasoning_content: None,
            created_at: utc_now(),
            metadata: IndexMap::new(),
        }
    }

    fn call(id: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            tool_call_id: id.to_string(),
            name: "Read".to_string(),
            arguments_json: "{}".to_string(),
        }
    }

    fn result(id: &str, content: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_call_id: id.to_string(),
            content: content.to_string(),
            is_error: false,
            metadata: IndexMap::new(),
        }
    }

    fn ids(messages: &[Message]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for message in messages {
            for block in &message.content_blocks {
                match block {
                    ContentBlock::ToolUse { tool_call_id, .. } => {
                        out.push(format!("use:{tool_call_id}"))
                    }
                    ContentBlock::ToolResult { tool_call_id, .. } => {
                        out.push(format!("res:{tool_call_id}"))
                    }
                    ContentBlock::Text { text, .. } => out.push(format!("text:{text}")),
                    _ => {}
                }
            }
        }
        out
    }

    #[test]
    fn a_write_call_reports_its_path_and_its_length() {
        let parsed = parse_write_call(r#"{"path": "  a.md  ", "content": "привет"}"#);
        assert_eq!(parsed, Some(("a.md".to_string(), 6)));
    }

    #[test]
    fn a_call_without_a_body_or_a_path_reports_nothing() {
        assert!(parse_write_call(r#"{"path": "a.md"}"#).is_none());
        assert!(parse_write_call(r#"{"path": "a.md", "content": ""}"#).is_none());
        assert!(parse_write_call(r#"{"content": "body"}"#).is_none());
        assert!(parse_write_call("not json").is_none());
        assert!(parse_write_call("[1,2]").is_none());
    }

    #[test]
    fn the_alias_is_read_before_the_canonical_name() {
        let parsed = parse_write_call(r#"{"path": "b.md", "file_path": "a.md", "content": "x"}"#);
        assert_eq!(parsed, Some(("a.md".to_string(), 1)));
    }

    #[test]
    fn an_answer_naming_the_path_or_the_filename_matches() {
        assert!(answer_names_file(
            "saved to `docs/Report.MD`",
            "docs/report.md"
        ));
        assert!(answer_names_file(
            "see report.md for the rest",
            "docs/report.md"
        ));
        assert!(answer_names_file(
            r"written to docs\report.md",
            "./docs/report.md/"
        ));
        assert!(!answer_names_file("all done", "docs/report.md"));
        assert!(!answer_names_file("anything", "  "));
    }

    #[test]
    fn a_truncated_call_keeps_its_target_when_it_has_one() {
        let with_path = args(vec![("path", Value::from("a.md"))]);
        assert_eq!(
            truncated_call_state_path(&with_path).as_deref(),
            Some("a.md")
        );
        assert_eq!(truncated_call_path(&with_path), "a.md");
        let without = args(vec![("content", Value::from("x"))]);
        assert!(truncated_call_state_path(&without).is_none());
        assert_eq!(
            truncated_call_path(&without),
            TRUNCATED_CALL_DISPLAY_PLACEHOLDER
        );
    }

    #[test]
    fn the_paths_of_a_batch_are_ordered_and_unique() {
        let batch = vec![
            args(vec![("path", Value::from("a.md"))]),
            args(vec![("file_path", Value::from("b.md"))]),
            args(vec![("path", Value::from("a.md"))]),
            args(vec![]),
        ];
        assert_eq!(
            truncated_call_paths(&batch),
            vec![
                "a.md".to_string(),
                "b.md".to_string(),
                TRUNCATED_CALL_DISPLAY_PLACEHOLDER.to_string()
            ]
        );
    }

    #[test]
    fn only_a_valid_partial_body_is_salvaged() {
        assert_eq!(
            salvage_truncated_content(&args(vec![("content", Value::from("half"))])),
            "half"
        );
        assert_eq!(
            salvage_truncated_content(&args(vec![("content", Value::from(""))])),
            ""
        );
        assert_eq!(
            salvage_truncated_content(&args(vec![("content", Value::from(7))])),
            ""
        );
        assert_eq!(salvage_truncated_content(&args(vec![])), "");
    }

    #[test]
    fn a_cut_body_on_a_built_in_writer_is_the_chunkable_shape() {
        let cut = args(vec![("path", Value::from("a.md"))]);
        let required = vec!["content".to_string()];
        assert!(is_content_mutation_truncation(
            "Write", &cut, &required, None
        ));
        let uncut = args(vec![
            ("path", Value::from("a.md")),
            ("content", Value::from("x")),
        ]);
        assert!(!is_content_mutation_truncation(
            "Write", &uncut, &required, None
        ));
    }

    #[test]
    fn a_body_that_is_merely_optional_is_not_the_cut_shape() {
        let cut = args(vec![("path", Value::from("a.md"))]);
        assert!(!is_content_mutation_truncation("Write", &cut, &[], None));
        assert!(!is_content_mutation_truncation("Unknown", &cut, &[], None));
    }

    #[test]
    fn a_tenant_tool_must_opt_in_to_the_chunk_protocol() {
        let cut = args(vec![("path", Value::from("a.md"))]);
        let required = vec!["content".to_string()];
        assert!(!is_content_mutation_truncation(
            "Publish", &cut, &required, None
        ));
        assert!(is_content_mutation_truncation(
            "Publish",
            &cut,
            &required,
            Some(true)
        ));
        assert!(!is_content_mutation_truncation(
            "Read",
            &cut,
            &[],
            Some(true)
        ));
    }

    #[test]
    fn the_header_budget_falls_a_step_per_unproductive_prompt() {
        let mut constants = rc();
        constants.write_chunk_token_budget = 800;
        constants.truncation_chunk_recovery_repeat_budget_divisor = 2;
        constants.truncation_chunk_recovery_min_chunk_token_budget = 100;
        assert_eq!(lowered_header_budget(&constants, 0), 800);
        assert_eq!(lowered_header_budget(&constants, 1), 400);
        assert_eq!(lowered_header_budget(&constants, 2), 200);
        assert_eq!(lowered_header_budget(&constants, 3), 100);
        assert_eq!(lowered_header_budget(&constants, 99), 100);
    }

    #[test]
    fn a_step_of_one_holds_the_budget_still() {
        let mut constants = rc();
        constants.write_chunk_token_budget = 800;
        constants.truncation_chunk_recovery_repeat_budget_divisor = 1;
        constants.truncation_chunk_recovery_min_chunk_token_budget = 100;
        assert_eq!(lowered_header_budget(&constants, 5), 800);
    }

    #[test]
    fn a_floor_above_the_base_is_clamped_to_it() {
        let mut constants = rc();
        constants.write_chunk_token_budget = 100;
        constants.truncation_chunk_recovery_repeat_budget_divisor = 2;
        constants.truncation_chunk_recovery_min_chunk_token_budget = 900;
        assert_eq!(lowered_header_budget(&constants, 0), 100);
        assert_eq!(lowered_header_budget(&constants, 1), 100);
    }

    #[test]
    fn the_terminal_body_is_read_from_the_one_generic_field() {
        assert_eq!(
            terminal_candidate_message(&args(vec![("message", Value::from("  the answer  "))])),
            "the answer"
        );
        assert_eq!(
            terminal_candidate_message(&args(vec![("answer", Value::from("x"))])),
            ""
        );
        assert_eq!(
            terminal_candidate_message(&args(vec![("message", Value::from(7))])),
            ""
        );
    }

    #[test]
    fn the_draft_hash_is_stable_and_content_addressed() {
        let first = terminal_candidate_hash("the answer");
        assert_eq!(first, terminal_candidate_hash("the answer"));
        assert_ne!(first, terminal_candidate_hash("another answer"));
        assert_eq!(first.len(), 64);
    }

    #[test]
    fn an_operator_cannot_forge_a_runtime_key() {
        assert!(is_runtime_internal_metadata_key("tool_call_id"));
        assert!(is_runtime_internal_metadata_key(HELPERS_METADATA_KEY));
        assert!(is_runtime_internal_metadata_key("protocore.anything"));
        assert!(!is_runtime_internal_metadata_key("tenant_note"));
    }

    #[test]
    fn the_run_envelope_lands_except_where_it_would_shadow() {
        let mut metadata = args(vec![("tool_call_id", Value::from("real"))]);
        let envelope = args(vec![
            ("tenant_note", Value::from("keep")),
            ("tool_call_id", Value::from("forged")),
            (HELPERS_METADATA_KEY, Value::from("forged")),
        ]);
        merge_run_metadata_into(&mut metadata, &envelope);
        assert_eq!(metadata["tenant_note"], Value::from("keep"));
        assert_eq!(metadata["tool_call_id"], Value::from("real"));
        assert!(!metadata.contains_key(HELPERS_METADATA_KEY));
    }

    #[test]
    fn the_breaker_text_names_the_tool_in_both_halves() {
        let text = circuit_breaker_corrective_text("Search");
        assert_eq!(text.matches("'Search'").count(), 2);
        assert!(text.contains("disabled for the rest of this run"));
    }

    #[test]
    fn no_sections_add_no_system_message() {
        let messages = vec![message(MessageRole::User, vec![])];
        assert_eq!(prepend_system_sections(&[], &messages), messages);
        assert_eq!(
            prepend_system_sections(&[String::new(), String::new()], &messages),
            messages
        );
    }

    #[test]
    fn the_sections_join_into_one_leading_message() {
        let messages = vec![message(MessageRole::User, vec![])];
        let out = prepend_system_sections(
            &["first".to_string(), String::new(), "second".to_string()],
            &messages,
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].role, MessageRole::System);
        let ContentBlock::Text { text, .. } = &out[0].content_blocks[0] else {
            panic!("a text block");
        };
        assert_eq!(text, "first\n\nsecond");
    }

    #[test]
    fn a_call_with_no_result_gets_a_synthetic_one_right_after_it() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a")]),
            message(MessageRole::User, vec![ContentBlock::text_block("next")]),
        ];
        let repaired = repair_outbound_tool_pairing(&history, "gone");
        assert_eq!(ids(&repaired), vec!["use:a", "res:a", "text:next"]);
        let ContentBlock::ToolResult {
            content, is_error, ..
        } = &repaired[1].content_blocks[0]
        else {
            panic!("a tool result");
        };
        assert_eq!(content, "gone");
        assert!(is_error);
    }

    #[test]
    fn a_result_that_drifted_is_put_back_beside_its_call() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a")]),
            message(
                MessageRole::User,
                vec![ContentBlock::text_block("interrupt")],
            ),
            message(MessageRole::Tool, vec![result("a", "real")]),
        ];
        let repaired = repair_outbound_tool_pairing(&history, "gone");
        assert_eq!(ids(&repaired), vec!["use:a", "res:a", "text:interrupt"]);
        let ContentBlock::ToolResult { content, .. } = &repaired[1].content_blocks[0] else {
            panic!("a tool result");
        };
        assert_eq!(content, "real");
    }

    #[test]
    fn a_result_with_no_call_is_dropped() {
        let history = vec![message(MessageRole::Tool, vec![result("ghost", "x")])];
        assert!(repair_outbound_tool_pairing(&history, "gone").is_empty());
    }

    #[test]
    fn a_duplicate_call_id_survives_exactly_once() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a")]),
            message(MessageRole::Tool, vec![result("a", "real")]),
            message(MessageRole::Assistant, vec![call("a")]),
            message(MessageRole::Tool, vec![result("a", "again")]),
        ];
        let repaired = repair_outbound_tool_pairing(&history, "gone");
        assert_eq!(ids(&repaired), vec!["use:a", "res:a"]);
    }

    #[test]
    fn several_calls_in_one_turn_keep_their_order() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a"), call("b")]),
            message(MessageRole::Tool, vec![result("b", "second")]),
        ];
        let repaired = repair_outbound_tool_pairing(&history, "gone");
        assert_eq!(ids(&repaired), vec!["use:a", "use:b", "res:a", "res:b"]);
    }

    #[test]
    fn a_turn_of_nothing_but_duplicates_goes_away() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a")]),
            message(MessageRole::Tool, vec![result("a", "real")]),
            message(MessageRole::Assistant, vec![call("a")]),
        ];
        let repaired = repair_outbound_tool_pairing(&history, "gone");
        assert_eq!(repaired.len(), 2);
    }

    #[test]
    fn the_leading_system_message_is_left_where_it_is() {
        let history = vec![
            message(
                MessageRole::System,
                vec![ContentBlock::text_block("prefix")],
            ),
            message(MessageRole::User, vec![]),
        ];
        let (out, converted) = normalize_outbound_system_messages(&history);
        assert_eq!(converted, 0);
        assert_eq!(out[0].role, MessageRole::System);
    }

    #[test]
    fn a_later_system_message_becomes_a_user_one_with_its_content_intact() {
        let mut summary = message(
            MessageRole::System,
            vec![ContentBlock::text_block("summary")],
        );
        summary
            .metadata
            .insert("flag".to_string(), Value::Bool(true));
        let history = vec![
            message(
                MessageRole::System,
                vec![ContentBlock::text_block("prefix")],
            ),
            summary,
        ];
        let (out, converted) = normalize_outbound_system_messages(&history);
        assert_eq!(converted, 1);
        assert_eq!(out[1].role, MessageRole::User);
        assert_eq!(out[1].metadata["flag"], Value::Bool(true));
        assert_eq!(out[1].content_blocks.len(), 1);
    }

    #[test]
    fn nothing_to_pair_rebuilds_nothing() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a")]),
            message(MessageRole::Tool, vec![result("a", "real")]),
        ];
        let (out, inserted) = synthesize_missing_tool_results(&history, "gone");
        assert_eq!(inserted, 0);
        assert_eq!(out, history);
    }

    #[test]
    fn an_orphan_is_paired_where_it_stands_not_at_the_end() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a")]),
            message(
                MessageRole::User,
                vec![ContentBlock::text_block("recovery")],
            ),
        ];
        let (out, inserted) = synthesize_missing_tool_results(&history, "cancelled");
        assert_eq!(inserted, 1);
        assert_eq!(ids(&out), vec!["use:a", "res:a", "text:recovery"]);
    }

    #[test]
    fn pairing_the_same_transcript_twice_inserts_once() {
        let history = vec![message(MessageRole::Assistant, vec![call("a")])];
        let (once, first) = synthesize_missing_tool_results(&history, "cancelled");
        let (twice, second) = synthesize_missing_tool_results(&once, "cancelled");
        assert_eq!(first, 1);
        assert_eq!(second, 0);
        assert_eq!(twice, once);
    }

    #[test]
    fn a_trigger_names_every_skill_it_asks_for() {
        assert_eq!(
            triggered_command_names(
                "run <command-name>Deploy</command-name> then <COMMAND-NAME>Test</COMMAND-NAME>"
            ),
            vec!["Deploy".to_string(), "Test".to_string()]
        );
        assert!(triggered_command_names("<command-name> leading space</command-name>").is_empty());
        assert!(triggered_command_names("nothing here").is_empty());
    }

    fn tagged(mut message: Message, key: &str, value: Value) -> Message {
        message.metadata.insert(key.to_string(), value);
        message
    }

    fn prose(text: &str) -> Message {
        message(MessageRole::Assistant, vec![ContentBlock::text_block(text)])
    }

    #[test]
    fn a_seeded_turn_is_not_this_run() {
        let seeded = tagged(
            prose("earlier"),
            SESSION_HISTORY_SEED_METADATA_KEY,
            Value::Bool(true),
        );
        assert!(!is_this_run_message(&seeded));
        assert!(is_this_run_message(&prose("now")));
    }

    #[test]
    fn scaffolding_and_a_partial_are_not_the_models_own_words() {
        assert!(is_this_run_model_turn(&prose("now")));
        assert!(!is_this_run_model_turn(&tagged(
            prose("(empty)"),
            SYNTHETIC_RECOVERY_METADATA_KEY,
            Value::from("post_tool_empty_nudge")
        )));
        assert!(!is_this_run_model_turn(&tagged(
            prose("half"),
            PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
            Value::Bool(true)
        )));
        assert!(!is_this_run_model_turn(&message(MessageRole::User, vec![])));
    }

    #[test]
    fn a_seeded_answer_does_not_answer_this_run() {
        let history = vec![tagged(
            prose("the earlier reply"),
            SESSION_HISTORY_SEED_METADATA_KEY,
            Value::Bool(true),
        )];
        assert!(!run_has_final_answer(
            history.iter().filter(|m| is_this_run_model_turn(m))
        ));
    }

    #[test]
    fn any_real_visible_prose_answers_the_run() {
        let history = vec![prose("   "), prose("here it is")];
        assert!(run_has_final_answer(
            history.iter().filter(|m| is_this_run_model_turn(m))
        ));
    }

    #[test]
    fn prose_before_the_last_work_is_narration() {
        let history = vec![
            prose("working on it"),
            message(MessageRole::Assistant, vec![call("a")]),
            message(MessageRole::Tool, vec![result("a", "done")]),
        ];
        assert!(!has_visible_assistant_prose_after_work(
            &history, "Finalize", 0
        ));
        assert_eq!(visible_answer_after_work(&history, "Finalize"), "");
    }

    #[test]
    fn prose_after_the_last_work_is_the_answer() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a")]),
            message(MessageRole::Tool, vec![result("a", "done")]),
            prose("here is the report"),
        ];
        assert!(has_visible_assistant_prose_after_work(
            &history, "Finalize", 0
        ));
        assert_eq!(
            visible_answer_after_work(&history, "Finalize"),
            "here is the report"
        );
    }

    #[test]
    fn the_terminal_gate_does_not_move_the_window() {
        let terminal = ContentBlock::ToolUse {
            tool_call_id: "f".to_string(),
            name: "Finalize".to_string(),
            arguments_json: "{}".to_string(),
        };
        let history = vec![
            prose("the answer"),
            message(MessageRole::Assistant, vec![terminal]),
        ];
        assert!(has_visible_assistant_prose_after_work(
            &history, "Finalize", 0
        ));
        assert_eq!(
            visible_answer_after_work(&history, "Finalize"),
            "the answer"
        );
    }

    #[test]
    fn a_floor_rules_out_prose_that_says_too_little() {
        let history = vec![prose("ok")];
        assert!(has_visible_assistant_prose_after_work(
            &history, "Finalize", 0
        ));
        assert!(!has_visible_assistant_prose_after_work(
            &history, "Finalize", 10
        ));
    }

    #[test]
    fn scaffolding_is_not_the_answer_but_its_work_still_counts() {
        let synthetic = tagged(
            message(MessageRole::Assistant, vec![call("a")]),
            SYNTHETIC_RECOVERY_METADATA_KEY,
            Value::from("longfile_salvage"),
        );
        let history = vec![prose("earlier prose"), synthetic];
        assert_eq!(visible_answer_after_work(&history, "Finalize"), "");
    }

    #[test]
    fn the_call_behind_a_result_is_found_from_the_newest_turn() {
        let history = vec![
            message(MessageRole::Assistant, vec![call("a")]),
            message(MessageRole::Tool, vec![result("a", "x")]),
        ];
        assert_eq!(
            tool_name_for_call_id(&history, "a").as_deref(),
            Some("Read")
        );
        assert!(tool_name_for_call_id(&history, "ghost").is_none());
        assert!(history_has_tool_result(&history, "a"));
        assert!(!history_has_tool_result(&history, "ghost"));
    }

    fn terminal_result(id: &str, is_error: bool, flagged: bool) -> ContentBlock {
        let mut metadata: IndexMap<String, Value> = IndexMap::new();
        if flagged {
            metadata.insert(TERMINAL_TOOL_METADATA_KEY.to_string(), Value::Bool(true));
        }
        ContentBlock::ToolResult {
            tool_call_id: id.to_string(),
            content: "the answer".to_string(),
            is_error,
            metadata,
        }
    }

    fn terminal_call(id: &str, name: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            tool_call_id: id.to_string(),
            name: name.to_string(),
            arguments_json: "{}".to_string(),
        }
    }

    #[test]
    fn a_flagged_success_answers_a_tenant_with_no_declared_tool() {
        let history = vec![
            message(MessageRole::Assistant, vec![terminal_call("f", "Anything")]),
            message(MessageRole::Tool, vec![terminal_result("f", false, true)]),
        ];
        assert!(history_has_terminal_tool_result(&history, None));
        assert!(history_tool_result_is_terminal(&history, "f", None));
    }

    #[test]
    fn a_declared_tenant_is_only_answered_through_its_own_tool() {
        let history = vec![
            message(MessageRole::Assistant, vec![terminal_call("f", "Foreign")]),
            message(MessageRole::Tool, vec![terminal_result("f", false, true)]),
        ];
        assert!(!history_has_terminal_tool_result(
            &history,
            Some("Finalize")
        ));
        assert!(!history_tool_result_is_terminal(
            &history,
            "f",
            Some("Finalize")
        ));
    }

    #[test]
    fn a_failed_or_unflagged_result_never_answers() {
        let failed = vec![
            message(MessageRole::Assistant, vec![terminal_call("f", "Finalize")]),
            message(MessageRole::Tool, vec![terminal_result("f", true, true)]),
        ];
        assert!(!history_has_terminal_tool_result(&failed, Some("Finalize")));
        assert!(!history_tool_result_is_terminal(
            &failed,
            "f",
            Some("Finalize")
        ));
        let unflagged = vec![
            message(MessageRole::Assistant, vec![terminal_call("f", "Finalize")]),
            message(MessageRole::Tool, vec![terminal_result("f", false, false)]),
        ];
        assert!(!history_has_terminal_tool_result(
            &unflagged,
            Some("Finalize")
        ));
        assert!(!history_tool_result_is_terminal(
            &unflagged,
            "f",
            Some("Finalize")
        ));
    }

    #[test]
    fn an_earlier_runs_answer_does_not_disarm_this_one() {
        let history = vec![
            tagged(
                message(MessageRole::Assistant, vec![terminal_call("f", "Finalize")]),
                SESSION_HISTORY_SEED_METADATA_KEY,
                Value::Bool(true),
            ),
            tagged(
                message(MessageRole::Tool, vec![terminal_result("f", false, true)]),
                SESSION_HISTORY_SEED_METADATA_KEY,
                Value::Bool(true),
            ),
        ];
        assert!(!history_has_terminal_tool_result(
            &history,
            Some("Finalize")
        ));
    }

    #[test]
    fn the_refusal_names_both_tools() {
        let refusal = terminal_only_error_message(Some("Finalize"), "Bash");
        assert!(refusal.contains("'Bash'"));
        assert!(refusal.contains("call Finalize now"));
        assert!(terminal_only_error_message(None, "Bash").contains("the configured terminal tool"));
    }

    #[test]
    fn the_canonical_slot_is_counted_before_the_older_one() {
        assert_eq!(
            count_terminal_answer_cited_refs(&args(vec![
                ("refs", serde_json::json!(["a", " ", "b"])),
                ("sources", serde_json::json!(["c", "d", "e"])),
            ])),
            2
        );
    }

    #[test]
    fn the_older_slot_answers_when_the_canonical_one_is_empty() {
        assert_eq!(
            count_terminal_answer_cited_refs(&args(vec![
                ("refs", serde_json::json!([])),
                ("sources", serde_json::json!(["c"])),
            ])),
            1
        );
        assert_eq!(count_terminal_answer_cited_refs(&args(vec![])), 0);
        assert_eq!(
            count_terminal_answer_cited_refs(&args(vec![("refs", Value::from("a"))])),
            0
        );
    }

    #[test]
    fn no_matchers_match_everything() {
        assert!(hook_matchers_could_match_tool(&IndexMap::new(), "Read"));
    }

    #[test]
    fn a_matcher_on_another_field_could_always_match() {
        let matchers = args(vec![("tool_input.path", Value::from("/etc"))]);
        assert!(hook_matchers_could_match_tool(&matchers, "Read"));
    }

    #[test]
    fn the_scalar_shorthand_is_an_equality_test() {
        assert!(hook_matchers_could_match_tool(
            &args(vec![("tool_name", Value::from("Read"))]),
            "Read"
        ));
        assert!(!hook_matchers_could_match_tool(
            &args(vec![("tool_name", Value::from("Read"))]),
            "Bash"
        ));
    }

    #[test]
    fn the_membership_operators_read_the_list() {
        let inside = args(vec![(
            "tool_name",
            serde_json::json!({"$in": ["Read", "Grep"]}),
        )]);
        assert!(hook_matchers_could_match_tool(&inside, "Read"));
        assert!(!hook_matchers_could_match_tool(&inside, "Bash"));
        let outside = args(vec![("tool_name", serde_json::json!({"$nin": ["Read"]}))]);
        assert!(!hook_matchers_could_match_tool(&outside, "Read"));
        assert!(hook_matchers_could_match_tool(&outside, "Bash"));
    }

    #[test]
    fn the_equality_operators_read_the_name() {
        let equal = args(vec![("tool_name", serde_json::json!({"$eq": "Read"}))]);
        assert!(hook_matchers_could_match_tool(&equal, "Read"));
        assert!(!hook_matchers_could_match_tool(&equal, "Bash"));
        let unequal = args(vec![("tool_name", serde_json::json!({"$ne": "Read"}))]);
        assert!(!hook_matchers_could_match_tool(&unequal, "Read"));
        assert!(hook_matchers_could_match_tool(&unequal, "Bash"));
    }

    #[test]
    fn only_a_demand_for_absence_can_fail_the_existence_test() {
        assert!(hook_matchers_could_match_tool(
            &args(vec![("tool_name", serde_json::json!({"$exists": true}))]),
            "Read"
        ));
        assert!(!hook_matchers_could_match_tool(
            &args(vec![("tool_name", serde_json::json!({"$exists": false}))]),
            "Read"
        ));
    }

    fn regex(pattern: &str) -> IndexMap<String, Value> {
        args(vec![("tool_name", serde_json::json!({"$regex": pattern}))])
    }

    #[test]
    fn a_pattern_is_anchored_at_both_ends() {
        assert!(hook_matchers_could_match_tool(&regex("Re.d"), "Read"));
        assert!(!hook_matchers_could_match_tool(&regex("Re.d"), "ReadFile"));
        assert!(!hook_matchers_could_match_tool(&regex("ead"), "Read"));
        // The wrapper's `$` passes one trailing newline, as Python's does.
        assert!(hook_matchers_could_match_tool(&regex("Read"), "Read\n"));
        assert!(!hook_matchers_could_match_tool(&regex("Read"), "Read\n\n"));
        // A pattern may close the wrapper's group; every branch still has to
        // match at the start of the name.
        assert!(hook_matchers_could_match_tool(
            &regex("Read)|(Write"),
            "Write"
        ));
        assert!(!hook_matchers_could_match_tool(
            &regex("Read)|(Write"),
            "xWrite"
        ));
        assert!(hook_matchers_could_match_tool(
            &regex("Read)|(Write"),
            "ReadFile"
        ));
    }

    #[test]
    fn a_pattern_reads_lookaround_and_backreferences() {
        assert!(hook_matchers_could_match_tool(&regex("(?!Read).*"), "Bash"));
        assert!(!hook_matchers_could_match_tool(
            &regex("(?!Read).*"),
            "Read"
        ));
        assert!(hook_matchers_could_match_tool(&regex("(ab)\\1"), "abab"));
        // A backreference is answered "could match": the engines disagree on
        // what a group repeated by `+` holds, so this one is not decided here.
        assert!(hook_matchers_could_match_tool(&regex("(ab)\\1"), "abba"));
        assert!(hook_matchers_could_match_tool(&regex("(?i:read)"), "READ"));
    }

    #[test]
    fn a_pattern_the_engine_cannot_compile_could_match() {
        // Python's `re` refuses these and the reference answers "no match";
        // the engine here cannot tell that refusal from a pattern it merely
        // reads differently, so it keeps the call where a hook can see it.
        for unread in ["(", "[a", "a)", "\\", "(?P<n>a)(?P=m)"] {
            assert!(
                hook_matchers_could_match_tool(&regex(unread), "Read"),
                "{unread}"
            );
        }
        // Not a pattern at all matches nothing, as in the reference.
        let wrong_type = args(vec![("tool_name", serde_json::json!({"$regex": 7}))]);
        assert!(!hook_matchers_could_match_tool(&wrong_type, "Read"));
    }

    #[test]
    fn a_construct_the_engine_reads_differently_could_match() {
        // Each is compiled by both, and `re` matches the name here while the
        // engine would not.
        for (pattern, name) in [
            ("\\N{LATIN CAPITAL LETTER R}ead", "Read"),
            ("Read$|Write", "Read\n"),
            ("[[:alpha:]]+", "a]]"),
            ("[a&&b]+", "ab"),
            ("[~~a]+", "~a"),
            ("[a--b]+", "-"),
            ("[\\s]", "\u{1c}"),
            ("\\w", "\u{b2}"),
            ("(?P<x>a)(?(x)b)", "ab"),
            ("(?i:\u{130})", "i"),
            ("(?a:\\w+)", "Read"),
            ("\\<Read\\>", "<Read>"),
            ("a\\<b", "a<b"),
            ("Read\\>", "Read>"),
        ] {
            assert!(could_read_differently(pattern), "{pattern}");
            assert!(
                hook_matchers_could_match_tool(&regex(pattern), name),
                "{pattern}"
            );
        }
        // What the two read alike is still answered by the engine.
        for pattern in [
            "Read|Write",
            "[]a]+",
            "[^]a]",
            "[a-c-e]",
            "\\$",
            "[$]",
            "(?:R)ead",
            "(?=R)Read",
            "(?P<n>R)",
        ] {
            assert!(!could_read_differently(pattern), "{pattern}");
        }
        assert!(!hook_matchers_could_match_tool(
            &regex("Read|Write"),
            "Bash"
        ));
    }

    #[test]
    fn an_escaped_punctuation_character_matches_itself_as_in_re() {
        // `re` reads a backslash before any ASCII punctuation or a space as
        // that character, inside a class and out, so each of these matches
        // its name there; the answer here must not be "no match".
        let punctuation = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~ ";
        for c in punctuation.chars() {
            for (pattern, name) in [
                (format!("\\{c}"), format!("{c}")),
                (format!("x\\{c}"), format!("x{c}")),
                (format!("\\{c}x"), format!("{c}x")),
                (format!("[\\{c}]"), format!("{c}")),
                (format!("Read\\{c}"), format!("Read{c}")),
                (format!("\\{c}Read"), format!("{c}Read")),
            ] {
                assert!(
                    hook_matchers_could_match_tool(&regex(&pattern), &name),
                    "{pattern}"
                );
            }
        }
    }

    #[test]
    fn a_group_repeated_by_plus_and_referenced_again_could_match() {
        for (pattern, name) in [
            ("(a*)+\\1", "a"),
            ("(a?)+\\1", "a"),
            ("(a*)+b\\1", "ab"),
            ("(a*)+(?=\\1)", "a"),
            ("(?P<g>a*)+(?P=g)", "a"),
        ] {
            assert!(
                hook_matchers_could_match_tool(&regex(pattern), name),
                "{pattern}"
            );
        }
    }

    #[test]
    fn only_escapes_both_engines_read_alike_are_answered_by_the_engine() {
        for alike in [
            "\\.",
            "\\-",
            "\\\\",
            "\\*",
            "\\ ",
            "\\t",
            "\\n",
            "\\x41",
            "\\x7f",
            "\\u0041",
            "\\U00000041",
            "[\\]]",
        ] {
            assert!(!could_read_differently(alike), "{alike}");
        }
        for differs in [
            "\\<",
            "\\>",
            "[\\<]",
            "\\A",
            "\\Z",
            "\\z",
            "\\G",
            "\\K",
            "\\R",
            "\\O",
            "\\e",
            "\\h",
            "\\p{L}",
            "\\k<n>",
            "\\g<1>",
            "\\0",
            "(a)\\10",
            "[\\1]",
            "\\x80",
            "\\x{41}",
            "\\x4",
            "\\u004",
            "\\é",
            "\\",
            "(a)\\1",
            "(?P<g>a*)+(?P=g)",
        ] {
            assert!(could_read_differently(differs), "{differs}");
        }
    }

    #[test]
    fn a_pattern_past_the_length_limit_could_match() {
        let long = "x".repeat(HOOK_PATTERN_MAX_LEN + 1);
        assert!(hook_matchers_could_match_tool(&regex(&long), "Read"));
        let at_limit = "x".repeat(HOOK_PATTERN_MAX_LEN);
        assert!(!hook_matchers_could_match_tool(&regex(&at_limit), "Read"));
    }

    #[test]
    fn a_hostile_pattern_neither_panics_nor_overflows_a_small_stack() {
        // A tokio worker's default stack. Deep nesting, a wide repeat of a
        // Unicode class and catastrophic backtracking are each answered.
        let hostile = [
            format!("{}a{}", "(".repeat(2000), ")".repeat(2000)),
            format!("{}a{}", "(?:".repeat(1000), ")".repeat(1000)),
            "\\b".repeat(2000),
            "[^a]{1000}{1000}".to_string(),
            "(a*)*b".to_string(),
            "(a|aa)+$".to_string(),
            format!("a{{{}}}", "9".repeat(3000)),
        ];
        let answered = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                hostile
                    .iter()
                    .map(|pattern| hook_matchers_could_match_tool(&regex(pattern), &"a".repeat(40)))
                    .collect::<Vec<bool>>()
                    .len()
            })
            .expect("spawn")
            .join()
            .expect("no panic, no overflow");
        assert_eq!(answered, 7);
    }

    #[test]
    fn a_pattern_is_compiled_once() {
        let pattern = "Cache(?=d)d";
        let first = EngineToolNamePatterns::compiled(pattern).expect("compiles");
        let second = EngineToolNamePatterns::compiled(pattern).expect("compiles");
        assert!(Arc::ptr_eq(&first, &second));
    }

    /// A host's own answer, recording what it was asked.
    struct Recorded {
        asked: std::cell::RefCell<Vec<(String, String)>>,
        answer: Result<bool, &'static str>,
    }

    impl ToolNamePatterns for Recorded {
        type Error = &'static str;

        fn tool_name_matches(&self, pattern: &str, name: &str) -> Result<bool, Self::Error> {
            self.asked
                .borrow_mut()
                .push((pattern.to_string(), name.to_string()));
            self.answer
        }
    }

    #[test]
    fn a_host_answers_the_pattern_and_what_it_raises_is_raised() {
        for (answer, expected) in [
            (Ok(true), Ok(true)),
            (Ok(false), Ok(false)),
            (Err("boom"), Err("boom")),
        ] {
            let host = Recorded {
                asked: Default::default(),
                answer,
            };
            assert_eq!(
                hook_matchers_could_match_tool_with(&regex("R.*"), "Read", &host),
                expected
            );
            assert_eq!(
                *host.asked.borrow(),
                vec![("R.*".to_string(), "Read".to_string())]
            );
        }
        // Nothing but `$regex` reaches the host.
        let host = Recorded {
            asked: Default::default(),
            answer: Err("asked"),
        };
        let equal = args(vec![("tool_name", serde_json::json!({"$eq": "Read"}))]);
        assert_eq!(
            hook_matchers_could_match_tool_with(&equal, "Read", &host),
            Ok(true)
        );
        assert!(host.asked.borrow().is_empty());
    }

    #[test]
    fn an_unknown_operator_could_match() {
        let matchers = args(vec![(
            "tool_name",
            serde_json::json!({"$whatever": "Read"}),
        )]);
        assert!(hook_matchers_could_match_tool(&matchers, "Bash"));
    }

    fn writer(id: &str, path: &str, content: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            tool_call_id: id.to_string(),
            name: "Write".to_string(),
            arguments_json: serde_json::json!({"path": path, "content": content}).to_string(),
        }
    }

    fn landed(id: &str, is_error: bool) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_call_id: id.to_string(),
            content: "ok".to_string(),
            is_error,
            metadata: IndexMap::new(),
        }
    }

    fn write_names() -> Vec<String> {
        vec!["Write".to_string(), "AppendFile".to_string()]
    }

    #[test]
    fn a_chunked_deliverable_sums_per_path() {
        let history = vec![
            message(MessageRole::Assistant, vec![writer("a", "r.md", "12345")]),
            message(MessageRole::Tool, vec![landed("a", false)]),
            message(MessageRole::Assistant, vec![writer("b", "r.md", "678")]),
            message(MessageRole::Tool, vec![landed("b", false)]),
            message(MessageRole::Assistant, vec![writer("c", "note.md", "x")]),
            message(MessageRole::Tool, vec![landed("c", false)]),
        ];
        let written = run_written_content_by_path(&history, &write_names());
        assert_eq!(written.get("r.md"), Some(&8));
        assert_eq!(written.get("note.md"), Some(&1));
    }

    #[test]
    fn a_write_that_failed_produced_nothing() {
        let history = vec![
            message(MessageRole::Assistant, vec![writer("a", "r.md", "12345")]),
            message(MessageRole::Tool, vec![landed("a", true)]),
        ];
        assert!(run_written_content_by_path(&history, &write_names()).is_empty());
    }

    #[test]
    fn a_write_nobody_answered_produced_nothing() {
        let history = vec![message(
            MessageRole::Assistant,
            vec![writer("a", "r.md", "12345")],
        )];
        assert!(run_written_content_by_path(&history, &write_names()).is_empty());
    }

    #[test]
    fn no_named_write_tools_counts_nothing() {
        let history = vec![
            message(MessageRole::Assistant, vec![writer("a", "r.md", "12345")]),
            message(MessageRole::Tool, vec![landed("a", false)]),
        ];
        assert!(run_written_content_by_path(&history, &[]).is_empty());
    }

    fn pointer_rc() -> RuntimeConstants {
        let mut rc = RuntimeConstants::default();
        rc.workspace_visible_to_user = false;
        rc.finalize_prose_gate_pointer_max_answer_fraction = 0.2;
        rc.finalize_prose_gate_pointer_min_written_chars = 100;
        rc.terminal_tool_nudge_file_write_tool_names = write_names();
        rc
    }

    fn wrote_and_said(path: &str, content_len: usize, answer: &str) -> Vec<Message> {
        vec![
            message(
                MessageRole::Assistant,
                vec![writer("a", path, &"x".repeat(content_len))],
            ),
            message(MessageRole::Tool, vec![landed("a", false)]),
            prose(answer),
        ]
    }

    #[test]
    fn an_answer_that_only_names_the_file_is_a_filing_notice() {
        let history = wrote_and_said("report.md", 1000, "Done. Saved to report.md.");
        let evidence =
            pointer_answer_evidence(&history, &pointer_rc(), "Finalize").expect("a filing notice");
        assert_eq!(evidence.0, "report.md");
        assert_eq!(evidence.2, 1000);
    }

    #[test]
    fn an_answer_carrying_the_substance_passes() {
        let history = wrote_and_said(
            "report.md",
            1000,
            &format!("report.md: {}", "y".repeat(400)),
        );
        assert!(pointer_answer_evidence(&history, &pointer_rc(), "Finalize").is_none());
    }

    #[test]
    fn an_answer_naming_no_file_passes() {
        let history = wrote_and_said("report.md", 1000, "Here is the short answer.");
        assert!(pointer_answer_evidence(&history, &pointer_rc(), "Finalize").is_none());
    }

    #[test]
    fn a_visible_workspace_makes_the_whole_test_inert() {
        let mut rc = pointer_rc();
        rc.workspace_visible_to_user = true;
        let history = wrote_and_said("report.md", 1000, "Done. Saved to report.md.");
        assert!(pointer_answer_evidence(&history, &rc, "Finalize").is_none());
    }

    #[test]
    fn either_bound_at_zero_switches_it_off() {
        let history = wrote_and_said("report.md", 1000, "Done. Saved to report.md.");
        let mut rc = pointer_rc();
        rc.finalize_prose_gate_pointer_max_answer_fraction = 0.0;
        assert!(pointer_answer_evidence(&history, &rc, "Finalize").is_none());
        let mut rc = pointer_rc();
        rc.finalize_prose_gate_pointer_min_written_chars = 0;
        assert!(pointer_answer_evidence(&history, &rc, "Finalize").is_none());
    }

    #[test]
    fn a_small_file_may_be_pointed_at_freely() {
        let history = wrote_and_said("scratch.md", 50, "Done. Saved to scratch.md.");
        assert!(pointer_answer_evidence(&history, &pointer_rc(), "Finalize").is_none());
    }

    #[test]
    fn the_largest_qualifying_file_is_the_one_named() {
        let mut history = wrote_and_said("small.md", 200, "");
        history.pop();
        history.push(message(
            MessageRole::Assistant,
            vec![writer("b", "big.md", &"x".repeat(2000))],
        ));
        history.push(message(MessageRole::Tool, vec![landed("b", false)]));
        history.push(prose("Done. small.md and big.md are saved."));
        let evidence =
            pointer_answer_evidence(&history, &pointer_rc(), "Finalize").expect("a filing notice");
        assert_eq!(evidence.0, "big.md");
    }

    #[test]
    fn the_nudge_names_the_tool_and_states_the_run_in_the_third_person() {
        let rc = RuntimeConstants::default();
        let text = resolved_terminal_tool_nudge_text(&rc, Some("Finalize"), true);
        assert!(text.contains("Finish now by calling Finalize"));
        assert!(text.starts_with("[internal control"));
        assert!(!text.contains("You have not"));
    }

    #[test]
    fn a_configured_nudge_takes_the_live_tool_name() {
        let mut rc = RuntimeConstants::default();
        rc.terminal_tool_nudge_text = "call {terminal_tool} now".to_string();
        assert_eq!(
            resolved_terminal_tool_nudge_text(&rc, Some("Answer"), true),
            "call Answer now"
        );
        assert_eq!(
            resolved_terminal_tool_nudge_text(&rc, None, true),
            "call the configured terminal tool now"
        );
    }

    #[test]
    fn a_run_owing_a_written_deliverable_is_steered_to_write_first() {
        let mut rc = RuntimeConstants::default();
        rc.terminal_tool_nudge_text = "call it".to_string();
        rc.terminal_tool_nudge_write_first_enabled = true;
        rc.terminal_tool_nudge_write_first_text = "write the file first".to_string();
        assert_eq!(
            resolved_terminal_tool_nudge_text(&rc, Some("Finalize"), false),
            "write the file first\n\ncall it"
        );
        assert_eq!(
            resolved_terminal_tool_nudge_text(&rc, Some("Finalize"), true),
            "call it"
        );
    }

    #[test]
    fn the_final_turn_reserve_only_reclaims_what_the_band_took() {
        let mut rc = RuntimeConstants::default();
        rc.terminal_synthesis_output_reserve_tokens = 500;
        assert_eq!(
            apply_terminal_synthesis_output_reserve(&rc, 100, 4000, true),
            500
        );
        assert_eq!(
            apply_terminal_synthesis_output_reserve(&rc, 100, 300, true),
            300
        );
        assert_eq!(
            apply_terminal_synthesis_output_reserve(&rc, 900, 4000, true),
            900
        );
        assert_eq!(
            apply_terminal_synthesis_output_reserve(&rc, 100, 4000, false),
            100
        );
        rc.terminal_synthesis_output_reserve_tokens = 0;
        assert_eq!(
            apply_terminal_synthesis_output_reserve(&rc, 100, 4000, true),
            100
        );
    }

    #[test]
    fn the_banked_paths_are_the_union_sorted_and_never_invented() {
        assert_eq!(
            observed_ref_refs(
                &["b.md".to_string(), " ".to_string()],
                &["a.md".to_string(), "b.md".to_string()]
            ),
            vec!["a.md".to_string(), "b.md".to_string()]
        );
        assert!(observed_ref_refs(&[], &[]).is_empty());
    }

    #[test]
    fn a_rate_limit_advances_without_a_verdict() {
        assert!(reason_permits_provider_advance(true, ""));
    }

    #[test]
    fn an_unclassified_provider_failure_does_not_advance() {
        assert!(!reason_permits_provider_advance(false, ""));
        assert!(!reason_permits_provider_advance(false, "content_policy"));
    }

    #[test]
    fn a_verdict_about_the_endpoint_advances() {
        for reason in PROVIDER_ADVANCE_REASONS {
            assert!(reason_permits_provider_advance(false, reason), "{reason}");
        }
    }

    #[test]
    fn the_backoff_doubles_and_is_capped() {
        let mut constants = rc();
        constants.llm_transient_error_retry_backoff_base_seconds = 1.0;
        constants.llm_transient_error_retry_backoff_max_seconds = 4.0;
        assert_eq!(transient_retry_backoff_seconds(&constants, 1, None), 1.0);
        assert_eq!(transient_retry_backoff_seconds(&constants, 2, None), 2.0);
        assert_eq!(transient_retry_backoff_seconds(&constants, 5, None), 4.0);
    }

    #[test]
    fn a_zero_base_with_nothing_stated_retries_at_once() {
        let mut constants = rc();
        constants.llm_transient_error_retry_backoff_base_seconds = 0.0;
        assert_eq!(transient_retry_backoff_seconds(&constants, 3, None), 0.0);
    }

    #[test]
    fn a_stated_wait_wins_but_is_still_capped() {
        let mut constants = rc();
        constants.llm_transient_error_retry_backoff_base_seconds = 1.0;
        constants.llm_transient_error_retry_backoff_max_seconds = 4.0;
        assert_eq!(
            transient_retry_backoff_seconds(&constants, 1, Some(3.0)),
            3.0
        );
        assert_eq!(
            transient_retry_backoff_seconds(&constants, 1, Some(99.0)),
            4.0
        );
        assert_eq!(
            transient_retry_backoff_seconds(&constants, 1, Some(-1.0)),
            1.0
        );
    }

    #[test]
    fn reasoning_is_always_collapsed() {
        assert_eq!(
            content_block_visibility(ProviderDeltaKind::Thinking, false, false),
            BlockVisibility::Collapsed
        );
    }

    #[test]
    fn ambiguity_resolves_to_the_visible_side() {
        assert_eq!(
            content_block_visibility(ProviderDeltaKind::Text, false, false),
            BlockVisibility::Public
        );
    }

    #[test]
    fn either_settled_fact_collapses_the_block() {
        assert_eq!(
            content_block_visibility(ProviderDeltaKind::Text, true, false),
            BlockVisibility::Collapsed
        );
        assert_eq!(
            content_block_visibility(ProviderDeltaKind::Text, false, true),
            BlockVisibility::Collapsed
        );
    }

    #[test]
    fn the_split_needs_the_switch_the_room_and_a_delegation() {
        let mut constants = rc();
        constants.delegated_answer_narration_split_enabled = true;
        constants.delegated_answer_narration_scan_chars = 400;
        assert!(answer_narration_split_active(&constants, true));
        assert!(!answer_narration_split_active(&constants, false));
        constants.delegated_answer_narration_scan_chars = 0;
        assert!(!answer_narration_split_active(&constants, true));
    }

    fn narration_rc() -> RuntimeConstants {
        let mut constants = rc();
        constants.delegated_answer_narration_split_enabled = true;
        constants.delegated_answer_narration_scan_chars = 400;
        constants.delegated_answer_narration_min_answer_chars = 20;
        constants
    }

    #[test]
    fn text_without_narration_is_handed_back_whole() {
        let split = settled_narration_split(&narration_rc(), "Just the answer.", true);
        assert_eq!(split, Some((String::new(), "Just the answer.".to_string())));
    }

    #[test]
    fn a_streaming_block_that_has_not_settled_waits() {
        let split = settled_narration_split(
            &narration_rc(),
            "Теперь у меня есть все материалы. Составлю итоговый",
            false,
        );
        assert!(split.is_none());
    }

    #[test]
    fn narration_with_a_substantial_answer_behind_it_splits() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый обзор. Вот подробный ответ на ваш вопрос.";
        let (head, tail) = settled_narration_split(&narration_rc(), text, true).expect("a split");
        assert!(head.ends_with("обзор."));
        assert!(tail.starts_with(" Вот"));
        assert_eq!(format!("{head}{tail}"), text);
    }

    #[test]
    fn narration_and_little_else_stays_whole() {
        let text = "Теперь у меня есть все материалы. Составлю итоговый обзор. Готово.";
        let split = settled_narration_split(&narration_rc(), text, true);
        assert_eq!(split, Some((String::new(), text.to_string())));
    }

    #[test]
    fn the_stored_blocks_concatenate_to_the_text() {
        let blocks = split_answer_text_blocks("narrationANSWER", 9);
        assert_eq!(blocks.len(), 2);
        let ContentBlock::Text {
            text: head,
            visibility,
        } = &blocks[0]
        else {
            panic!("a text block");
        };
        assert_eq!(head, "narration");
        assert_eq!(*visibility, BlockVisibility::Collapsed);
        let ContentBlock::Text { text: tail, .. } = &blocks[1] else {
            panic!("a text block");
        };
        assert_eq!(tail, "ANSWER");
    }

    #[test]
    fn a_cut_point_outside_the_text_leaves_one_block() {
        assert_eq!(split_answer_text_blocks("body", 0).len(), 1);
        assert_eq!(split_answer_text_blocks("body", 4).len(), 1);
        assert_eq!(split_answer_text_blocks("body", 99).len(), 1);
    }

    #[test]
    fn the_cut_point_counts_characters() {
        let blocks = split_answer_text_blocks("привет мир", 6);
        let ContentBlock::Text { text: head, .. } = &blocks[0] else {
            panic!("a text block");
        };
        assert_eq!(head, "привет");
    }

    #[test]
    fn without_a_terminal_tool_every_call_proves_another_turn() {
        assert!(tool_call_continues_run(None, None));
        assert!(tool_call_continues_run(None, Some("Read")));
    }

    #[test]
    fn the_terminal_tool_and_an_unnamed_call_prove_nothing() {
        assert!(!tool_call_continues_run(Some("Finalize"), Some("Finalize")));
        assert!(!tool_call_continues_run(Some("Finalize"), None));
        assert!(tool_call_continues_run(Some("Finalize"), Some("Read")));
    }

    #[test]
    fn the_prefix_is_stripped_before_the_name_is_compared() {
        assert_eq!(strip_tool_name_prefix("tool:Finalize"), "Finalize");
        assert_eq!(strip_tool_name_prefix("Finalize"), "Finalize");
        assert!(is_terminal_tool_name("tool:Finalize", "Finalize"));
        assert!(!is_terminal_tool_name("FinalizeFile", "Finalize"));
    }

    fn result_block(metadata: Vec<(&str, Value)>) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_call_id: "c1".to_string(),
            content: "ok".to_string(),
            is_error: false,
            metadata: metadata
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        }
    }

    #[test]
    fn a_call_to_the_terminal_tool_is_not_work() {
        let block = ContentBlock::ToolUse {
            tool_call_id: "c1".to_string(),
            name: "Finalize".to_string(),
            arguments_json: "{}".to_string(),
        };
        assert!(!is_non_terminal_tool_activity(&block, "Finalize"));
    }

    #[test]
    fn a_named_result_is_judged_by_its_name() {
        assert!(!is_non_terminal_tool_activity(
            &result_block(vec![("tool_name", Value::from("Finalize"))]),
            "Finalize"
        ));
        assert!(is_non_terminal_tool_activity(
            &result_block(vec![("tool_name", Value::from("Read"))]),
            "Finalize"
        ));
    }

    #[test]
    fn an_unnamed_result_is_judged_by_the_terminal_flag() {
        assert!(!is_non_terminal_tool_activity(
            &result_block(vec![(TERMINAL_TOOL_METADATA_KEY, Value::Bool(true))]),
            "Finalize"
        ));
        assert!(is_non_terminal_tool_activity(
            &result_block(vec![]),
            "Finalize"
        ));
    }

    #[test]
    fn prose_is_not_tool_activity() {
        assert!(!is_non_terminal_tool_activity(
            &ContentBlock::text_block("hello"),
            "Finalize"
        ));
    }

    #[test]
    fn a_token_shaped_reason_is_echoed() {
        assert_eq!(
            safe_finalization_reason_suffix(Some(&Value::from("run_work_budget"))),
            " (reason: run_work_budget)"
        );
        assert_eq!(
            safe_finalization_reason_suffix(Some(&Value::from("retry budget 2.0"))),
            " (reason: retry budget 2.0)"
        );
    }

    #[test]
    fn anything_else_is_dropped_from_the_visible_line() {
        for reason in [
            Value::from(""),
            Value::from(7),
            Value::from("has\nnewline"),
            Value::from("<b>markup</b>"),
            Value::from("_leading_underscore"),
            Value::from("x".repeat(65)),
        ] {
            assert_eq!(
                safe_finalization_reason_suffix(Some(&reason)),
                "",
                "{reason}"
            );
        }
        assert_eq!(safe_finalization_reason_suffix(None), "");
    }

    fn structured(recommended: bool, reason: Option<&str>) -> IndexMap<String, Value> {
        let mut inner = serde_json::Map::new();
        inner.insert(
            STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY.to_string(),
            Value::Bool(recommended),
        );
        if let Some(reason) = reason {
            inner.insert(STRUCTURED_ERROR_REASON_KEY.to_string(), Value::from(reason));
        }
        let mut metadata: IndexMap<String, Value> = IndexMap::new();
        metadata.insert(
            DISPATCH_STRUCTURED_ERROR_METADATA_KEY.to_string(),
            Value::Object(inner),
        );
        metadata
    }

    #[test]
    fn a_plain_outcome_keeps_its_content_exactly() {
        assert_eq!(
            tool_result_content_with_finalization_hint("boom", &IndexMap::new()),
            "boom"
        );
        assert_eq!(
            tool_result_content_with_finalization_hint("boom", &structured(false, None)),
            "boom"
        );
    }

    #[test]
    fn a_give_up_appends_one_hint_after_the_error_text() {
        let hinted =
            tool_result_content_with_finalization_hint("boom", &structured(true, Some("quota")));
        assert!(hinted.starts_with("boom\n\n[finalization-recommended]"));
        assert!(hinted.contains("(reason: quota)"));
        assert_eq!(hinted.matches("[finalization-recommended]").count(), 1);
    }

    #[test]
    fn a_give_up_with_no_error_text_is_the_hint_alone() {
        let hinted = tool_result_content_with_finalization_hint("", &structured(true, None));
        assert!(hinted.starts_with("[finalization-recommended]"));
        assert!(!hinted.contains("(reason:"));
    }
}
