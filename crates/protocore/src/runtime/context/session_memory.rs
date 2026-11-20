// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/session_memory.py @ 0e80b0c.
//!
//! Persistent cross-run session memory: a running summary the host folds
//! once per run (the model call is the host's; the crate only assembles),
//! and an artifact registry read from file-writing tool calls by argument
//! slot. [`fold_run`] is the update step, [`build_seed`] the seed step.

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::{ToolArgumentSlot, ToolRoleMap, WORKSPACE_MUTATION_ROLES};
use crate::contracts::types::{
    COMPACTION_REFERENCE_METADATA_KEY, ContentBlock, Message, MessageRole,
    SESSION_HISTORY_SEED_METADATA_KEY,
};
use crate::json_utils::decode::loads_lenient;
use crate::runtime::context::compaction::{estimate_history_tokens, estimate_message_tokens};
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::tool_arguments::string_argument;
use crate::runtime::wire_format::py_strip;

/// The sentinel after the running-summary block (`END_OF_SUMMARY_MARKER`).
pub const END_OF_SUMMARY_MARKER: &str = "--- END OF CONTEXT SUMMARY — the message below is the current task; respond to it, not to the summary above ---";

/// Files the registry pins at most (`_MAX_FILES`).
pub const MAX_FILES: usize = 60;
/// Characters of one content snapshot kept (`_CONTENT_SNAPSHOT_MAX_CHARS`).
pub const CONTENT_SNAPSHOT_MAX_CHARS: usize = 4000;
/// Characters of one call's arguments in the fold input
/// (`_SERIALIZE_TOOL_ARGS_MAX_CHARS`).
pub const SERIALIZE_TOOL_ARGS_MAX_CHARS: usize = 240;
/// Characters of one tool result in the fold input
/// (`_SERIALIZE_TOOL_RESULT_MAX_CHARS`).
pub const SERIALIZE_TOOL_RESULT_MAX_CHARS: usize = 600;

/// The running-summary system prompt (`SUMMARY_SYSTEM`).
pub const SUMMARY_SYSTEM: &str = concat!(
    "You are a context-compression component for an autonomous agent. You ",
    "receive SOURCE MATERIAL (the session transcript to fold in — this is the ",
    "newest session turns, and on the first fold of a long session it may carry ",
    "the whole un-summarised history so far) and, optionally, a PREVIOUS SUMMARY ",
    "of everything before it. Produce ONE updated running summary of the whole ",
    "session so the agent can continue without re-reading the raw history.\n",
    "Write the summary under these FIXED SECTION HEADINGS, ALWAYS in this exact ",
    "order, even if a section is empty:\n",
    "  ORIGINAL ASK:\n",
    "  CONSTRAINTS & DECISIONS:\n",
    "  KEY FACTS & IDENTIFIERS:\n",
    "  PENDING / NEXT:\n",
    "  ARTIFACTS:\n",
    "RULES:\n",
    "- PRESERVE every fact already in the PREVIOUS SUMMARY; ADD the new facts ",
    "from the SOURCE MATERIAL. Carry forward EVERY prior fact VERBATIM. Never ",
    "drop, paraphrase, or replace a previously-recorded fact — especially never ",
    "replace a constraint, decision, or identifier with file/essay content.\n",
    "- CONSTRAINTS & DECISIONS and KEY FACTS & IDENTIFIERS are the HIGHEST ",
    "priority: every rule the user/agent stated (\"X MUST …\", limits, policies), ",
    "every decision, and every novel identifier/code/token/URL/version/number ",
    "goes here, copied VERBATIM (exact characters). If the summary must be ",
    "shortened to fit a budget, shorten ARTIFACTS first and NEVER drop a ",
    "constraint, decision, or identifier — those are the facts that cannot be ",
    "recovered elsewhere.\n",
    "- Capture VERBATIM, copying the exact characters: novel identifiers/codes, ",
    "version numbers, URLs, created/edited filenames and paths, document ",
    "headings (e.g. `## Heading`), numeric constraints/limits, and every ",
    "decision the user or agent made.\n",
    "- ARTIFACTS is for created/edited files: list each path and ONE short line ",
    "of what it is. Do NOT copy file BODIES / essay prose here — the exact file ",
    "contents are preserved separately in the artifact registry, so re-stating ",
    "them only crowds out the constraints and identifiers above.\n",
    "- Preserve exact tokens REGARDLESS OF LANGUAGE. The conversation may be in ",
    "Russian, English, or mixed (Русский, English, или смешанный) — copy ",
    "names/codes/paths/numbers exactly in their original script; do not ",
    "translate or normalise them.\n",
    "- Output ONLY the updated summary text under the fixed headings above. Do ",
    "not address the user."
);

/// The gap marker [`bound_catchup_source`] puts where it drops the middle.
const CATCHUP_GAP: &str = "[… earlier middle turns omitted from this summary source to fit the catch-up budget; their files are in the artifact registry and recent turns are in the raw tail …]";

/// The registry's heading line.
const LEDGER_HEADING: &str =
    "ARTIFACT REGISTRY — files created/edited this session (verbatim, authoritative):";

/// The file registry built from tool-call arguments (`ArtifactLedger`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArtifactLedger {
    /// The files tool calls touched, in order.
    pub files: Vec<String>,
    /// What was written to each, by path.
    pub content: IndexMap<String, String>,
}

impl ArtifactLedger {
    /// Whether it holds nothing.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// The durable per-session memory (`SessionMemory`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMemory {
    /// The summary of the session so far.
    pub running_summary: String,
    /// The files the session touched.
    pub ledger: ArtifactLedger,
    /// How many turns it covers.
    pub turn_index: i64,
    /// The tokens of everything it summarises.
    pub cumulative_raw_tokens: i64,
    /// How many folds left the summary unchanged in a row.
    pub stale_fold_count: i64,
}

impl SessionMemory {
    /// Whether it holds nothing.
    pub fn is_empty(&self) -> bool {
        self.turn_index == 0
            && self.running_summary.is_empty()
            && self.ledger.is_empty()
            && self.cumulative_raw_tokens == 0
    }
}

/// `text[:n]` by code points; `None` when the text is not longer.
fn clipped(text: &str, n: usize) -> Option<&str> {
    text.char_indices().nth(n).map(|(at, _)| &text[..at])
}

/// One message as fold input (`_serialize_message`).
pub fn serialize_message(message: &Message) -> String {
    let role = message.role.as_str().to_uppercase();
    let mut pieces: Vec<String> = Vec::new();
    for block in &message.content_blocks {
        match block {
            ContentBlock::Text(text) => {
                if !text.text.is_empty() {
                    pieces.push(text.text.clone());
                }
            }
            ContentBlock::ToolUse(call) => {
                let args = match clipped(&call.arguments_json, SERIALIZE_TOOL_ARGS_MAX_CHARS) {
                    Some(head) => format!("{head} …"),
                    None => call.arguments_json.clone(),
                };
                pieces.push(format!("[calls {}({args})]", call.name));
            }
            ContentBlock::ToolResult(result) => {
                let content = match clipped(&result.content, SERIALIZE_TOOL_RESULT_MAX_CHARS) {
                    Some(head) => format!("{head} …[truncated]"),
                    None => result.content.clone(),
                };
                pieces.push(format!("[tool result: {content}]"));
            }
            _ => {}
        }
    }
    let joined = pieces
        .iter()
        .filter(|p| !p.is_empty())
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    format!("[{role}] {}", py_strip(&joined))
}

/// The messages as fold input, one per line (`_serialize_turns`).
pub fn serialize_turns(messages: &[Arc<Message>]) -> String {
    messages
        .iter()
        .map(|m| serialize_message(m))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The fold's user message: the previous summary, then the source
/// (`build_summary_user_message`); `None` when the source is empty.
pub fn build_summary_user_message(
    prev_summary: &str,
    run_messages: &[Arc<Message>],
) -> Option<String> {
    let serialized = serialize_turns(run_messages);
    let serialized = py_strip(&serialized);
    if serialized.is_empty() {
        return None;
    }
    let mut out = String::new();
    if !prev_summary.is_empty() {
        out.push_str("PREVIOUS SUMMARY:\n");
        out.push_str(prev_summary);
        out.push_str("\n\n");
    }
    out.push_str("SOURCE MATERIAL (session transcript to fold in):\n");
    out.push_str(serialized);
    Some(out)
}

/// A call's arguments as an object, empty when they are not one
/// (`_parse_args`).
pub fn parse_args(arguments_json: &str) -> Value {
    match loads_lenient(arguments_json) {
        Ok(Value::Object(map)) => Value::Object(map),
        _ => Value::Object(serde_json::Map::new()),
    }
}

/// A tool whose call writes or edits a file, by its role
/// (`_is_file_write_tool`).
pub fn is_file_write_tool(name: &str, roles: &ToolRoleMap) -> bool {
    let held = roles.roles_of(Some(name));
    WORKSPACE_MUTATION_ROLES.iter().any(|r| held.contains(r))
}

/// The registry from a run's messages, folded into `base`
/// (`extract_artifacts`).
pub fn extract_artifacts(
    messages: &[Arc<Message>],
    base: Option<&ArtifactLedger>,
    roles: &ToolRoleMap,
) -> ArtifactLedger {
    let mut ledger = base.cloned().unwrap_or_default();
    let mut seen: std::collections::HashSet<String> = ledger.files.iter().cloned().collect();
    for message in messages {
        for block in &message.content_blocks {
            let ContentBlock::ToolUse(call) = block else {
                continue;
            };
            if !is_file_write_tool(&call.name, roles) {
                continue;
            }
            let args = parse_args(&call.arguments_json);
            let path = string_argument(&args, ToolArgumentSlot::Path, roles).unwrap_or("");
            if path.is_empty() {
                continue;
            }
            if !seen.contains(path) && ledger.files.len() < MAX_FILES {
                seen.insert(path.to_string());
                ledger.files.push(path.to_string());
            }
            if seen.contains(path)
                && let Some(content) = string_argument(&args, ToolArgumentSlot::Content, roles)
                && !content.is_empty()
            {
                let snapshot = clipped(content, CONTENT_SNAPSHOT_MAX_CHARS).unwrap_or(content);
                ledger
                    .content
                    .insert(path.to_string(), snapshot.to_string());
            }
        }
    }
    ledger
}

/// The registry as one block of text (`render_ledger`).
pub fn render_ledger(ledger: &ArtifactLedger) -> String {
    if ledger.is_empty() {
        return String::new();
    }
    let mut lines = vec![LEDGER_HEADING.to_string()];
    for path in &ledger.files {
        match ledger.content.get(path).filter(|s| !s.is_empty()) {
            Some(snapshot) => lines.push(format!("- {path}\n  current content:\n{snapshot}")),
            None => lines.push(format!("- {path}")),
        }
    }
    lines.join("\n")
}

/// What [`fold_run`] produced (`FoldResult`). `notes` keeps the
/// reference's key order.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FoldResult {
    /// The memory after the fold.
    pub memory: SessionMemory,
    /// Whether the summary changed.
    pub summary_updated: bool,
    /// Counts the fold reports, by name.
    pub notes: IndexMap<String, i64>,
}

/// `str.rstrip()`.
fn py_rstrip(text: &str) -> &str {
    text.trim_end_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// Truncate the carried summary past the cap (`_cap_running_summary`).
pub fn cap_running_summary(summary: &str, rc: &LoopConstants) -> String {
    let cap = rc.session_memory_running_summary_token_cap;
    if cap <= 0 {
        return summary.to_string();
    }
    let tokens = estimate_tokens(summary, rc);
    if tokens <= cap {
        return summary.to_string();
    }
    let current = tokens.max(1);
    let len = summary.chars().count();
    let keep = 1usize.max((len as f64 * cap as f64 / current as f64) as usize);
    let head = clipped(summary, keep).unwrap_or(summary);
    py_rstrip(head).to_string()
}

/// Fold one finished run into `memory` (`fold_run`); `memory` is not
/// changed.
pub fn fold_run(
    memory: &SessionMemory,
    run_messages: &[Arc<Message>],
    new_summary_text: Option<&str>,
    rc: &LoopConstants,
    roles: &ToolRoleMap,
) -> FoldResult {
    let ledger = extract_artifacts(run_messages, Some(&memory.ledger), roles);
    let mut running = memory.running_summary.clone();
    let mut summary_updated = false;
    let candidate = py_strip(new_summary_text.unwrap_or(""));
    if !candidate.is_empty() {
        running = cap_running_summary(candidate, rc);
        summary_updated = true;
    }
    let run_tokens = estimate_history_tokens(run_messages, rc);
    let memory = SessionMemory {
        running_summary: running,
        ledger,
        turn_index: memory.turn_index + 1,
        cumulative_raw_tokens: memory.cumulative_raw_tokens + run_tokens,
        stale_fold_count: 0,
    };
    let mut notes = IndexMap::new();
    notes.insert("folded_messages".to_string(), run_messages.len() as i64);
    notes.insert("ledger_files".to_string(), memory.ledger.files.len() as i64);
    notes.insert(
        "running_summary_tokens".to_string(),
        estimate_tokens(&memory.running_summary, rc),
    );
    notes.insert(
        "cumulative_raw_tokens".to_string(),
        memory.cumulative_raw_tokens,
    );
    FoldResult {
        memory,
        summary_updated,
        notes,
    }
}

/// The size above which a session needs the running summary
/// (`summary_fold_threshold_tokens`).
pub fn summary_fold_threshold_tokens(seed_budget: i64, rc: &LoopConstants) -> i64 {
    let explicit = rc.session_memory_fold_min_tokens;
    if explicit > 0 {
        return explicit;
    }
    (seed_budget.max(0) as f64 * rc.session_memory_tail_budget_fraction) as i64
}

/// Whether the running-summary fold is needed (`running_summary_needed`).
pub fn running_summary_needed(
    cumulative_session_tokens: i64,
    seed_budget: i64,
    rc: &LoopConstants,
) -> bool {
    cumulative_session_tokens > summary_fold_threshold_tokens(seed_budget, rc)
}

/// The catch-up fold's source, both ends kept within `budget_tokens`
/// (`bound_catchup_source`).
pub fn bound_catchup_source(
    messages: &[Arc<Message>],
    budget_tokens: i64,
    rc: &LoopConstants,
) -> Vec<Arc<Message>> {
    if budget_tokens <= 0 || estimate_history_tokens(messages, rc) <= budget_tokens {
        return messages.to_vec();
    }
    let half = 1i64.max(budget_tokens.div_euclid(2));
    let mut head: Vec<Arc<Message>> = Vec::new();
    let mut used = 0i64;
    for message in messages {
        let tokens = estimate_message_tokens(message, rc);
        if used + tokens > half && !head.is_empty() {
            break;
        }
        head.push(message.clone());
        used += tokens;
    }
    let remaining = 0i64.max(budget_tokens - used);
    let tail = tail_by_budget(&messages[head.len()..], remaining, rc);
    if tail.is_empty() {
        return head;
    }
    let gap = Arc::new(Message::text_message(MessageRole::User, CATCHUP_GAP));
    head.push(gap);
    head.extend(tail);
    head
}

/// The newest messages within `budget_tokens`, never opening on a tool
/// result (`_tail_by_budget`).
pub fn tail_by_budget(
    messages: &[Arc<Message>],
    budget_tokens: i64,
    rc: &LoopConstants,
) -> Vec<Arc<Message>> {
    let mut tail: Vec<Arc<Message>> = Vec::new();
    let mut used = 0i64;
    for message in messages.iter().rev() {
        let tokens = estimate_message_tokens(message, rc);
        if used + tokens > budget_tokens && !tail.is_empty() {
            break;
        }
        tail.push(message.clone());
        used += tokens;
    }
    tail.reverse();
    let skip = tail
        .iter()
        .take_while(|m| m.role == MessageRole::Tool)
        .count();
    tail.drain(..skip);
    tail
}

fn with_flags(message: &Message, keys: &[&str]) -> Message {
    let mut copy = message.clone();
    for key in keys {
        copy.metadata.insert((*key).to_string(), Value::Bool(true));
    }
    copy
}

/// A copy tagged as a seeded prior-run turn (`_tag_seeded`).
pub fn tag_seeded(message: &Message) -> Message {
    with_flags(message, &[SESSION_HISTORY_SEED_METADATA_KEY])
}

/// A copy tagged as a seeded turn and a reference block
/// (`_tag_seeded_reference`).
pub fn tag_seeded_reference(message: &Message) -> Message {
    with_flags(
        message,
        &[
            SESSION_HISTORY_SEED_METADATA_KEY,
            COMPACTION_REFERENCE_METADATA_KEY,
        ],
    )
}

/// The running-summary block of a seed (`_summary_message`).
pub fn summary_message(running_summary: &str) -> Message {
    let body = format!(
        "[Running session summary — built incrementally across prior runs]\n{running_summary}\n\n{END_OF_SUMMARY_MARKER}"
    );
    tag_seeded_reference(&Message::text_message(MessageRole::User, body))
}

/// The registry block of a seed (`_ledger_message`).
pub fn ledger_message(ledger_text: &str) -> Message {
    tag_seeded_reference(&Message::text_message(MessageRole::User, ledger_text))
}

/// The seed to put before the new task (`build_seed`).
pub fn build_seed(
    memory: &SessionMemory,
    recent_tail: &[Arc<Message>],
    head: &[Arc<Message>],
    budget: i64,
    rc: &LoopConstants,
) -> Vec<Arc<Message>> {
    if memory.is_empty() && recent_tail.is_empty() {
        return Vec::new();
    }
    let protect = rc.session_memory_head_protect_messages;
    let head_len = head.len() as i64;
    let end = if protect >= 0 {
        protect.min(head_len)
    } else {
        (head_len + protect).max(0)
    } as usize;
    let head_messages: Vec<Arc<Message>> = head[..end]
        .iter()
        .map(|m| Arc::new(tag_seeded(m)))
        .collect();
    let summary = py_strip(&memory.running_summary);
    let summary_block: Vec<Arc<Message>> = if summary.is_empty() {
        Vec::new()
    } else {
        vec![Arc::new(summary_message(summary))]
    };
    let ledger_text = render_ledger(&memory.ledger);
    let ledger_block: Vec<Arc<Message>> = if ledger_text.is_empty() {
        Vec::new()
    } else {
        vec![Arc::new(ledger_message(&ledger_text))]
    };
    let cost = |items: &[Arc<Message>]| -> i64 {
        items.iter().map(|m| estimate_message_tokens(m, rc)).sum()
    };
    let fixed = cost(&head_messages) + cost(&summary_block) + cost(&ledger_block);
    let tail_budget = (budget as f64 * rc.session_memory_tail_budget_fraction) as i64;
    let remaining = 0i64.max(budget - fixed);
    let tail_budget = if remaining != 0 {
        tail_budget.min(remaining)
    } else {
        0
    };
    let tail = tail_by_budget(recent_tail, tail_budget, rc)
        .into_iter()
        .map(|m| Arc::new(tag_seeded(&m)));
    head_messages
        .into_iter()
        .chain(summary_block)
        .chain(ledger_block)
        .chain(tail)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_counts_code_points() {
        assert_eq!(clipped("абв", 2), Some("аб"));
        assert_eq!(clipped("аб", 2), None);
    }
}
