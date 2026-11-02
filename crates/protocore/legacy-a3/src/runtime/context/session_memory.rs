// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Persistent, structured cross-run session memory.
//!
//! PURE core module. The host loads and stores the durable memory and injects
//! the model client as a summarizer callback — this only computes.
//!
//! It implements a persistent iterative running summary that reaches exact-fact
//! recall at long contexts where a raw-seed approach collapses, at half the
//! prompt tokens, PLUS a structured artifact registry built ONLY from parsed
//! tool-call arguments.
//!
//! UNIVERSALITY / NO-HEURISTICS RULE: there is ZERO regex, ZERO
//! substring/keyword matching, and ZERO hardcoded text pattern anywhere in this
//! module. Semantic extraction — exact facts, headings, decisions, identifiers,
//! versions — is the job of the running summary, preserved by INSTRUCTING the
//! model in the summary system prompt to keep them verbatim and multilingual,
//! never by a text-scanning post-process. The artifact registry reads
//! STRUCTURED tool-call data by named key only: for a file-writing tool call,
//! the path argument names the file the agent created or edited, and the
//! content argument is kept as a verbatim snapshot. That is reading the actual
//! tool-invocation fields by key — universal and language-agnostic, not text
//! matching.
//!
//! Two persistent artifacts make up a session memory ([`SessionMemory`]):
//!
//! 1. A running summary, folded once per run from THAT run's local messages
//!    (delta-only: the prior summary is passed as PREVIOUS SUMMARY and only the
//!    new run's turns are SOURCE, so the summary is NEVER re-summarised — cost
//!    is linear in the number of runs, and fidelity is monotonic). The
//!    summarizer is an INJECTED callback, so the core never calls a model
//!    client.
//! 2. An artifact registry: a deterministic file registry mapping a path to the
//!    last verbatim content snapshot, read by key from a file-writing tool
//!    call's arguments. Pure structured field access.
//!
//! [`fold_run`] updates a memory from a finished run's messages (the UPDATE
//! step). [`build_seed`] assembles a memory, a recent raw tail, and the
//! original head into a wire-ready message list for the NEXT run (the SEED
//! step).
//!
//! The core does NOT call a model client and does NOT bridge to one via a
//! thread. The running-summary call lives in the HOST on its own event loop,
//! awaited directly under a timeout so a cancellation releases the provider's
//! inflight slot through its normal path. The core only builds the summary
//! prompt input via the pure [`build_summary_user_message`] — so the host
//! serialises exactly the same multilingual source material — and folds the
//! ALREADY-COMPUTED summary text into the memory in [`fold_run`].
//!
//! [`running_summary_needed`] lets the host SKIP the call entirely while the
//! whole prior session still fits in [`build_seed`]'s raw tail, where the
//! running summary would never be read: a short session does a ledger-only,
//! zero-call update.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contracts::runtime_constants::RuntimeConstants;
use crate::contracts::types::{
    COMPACTION_REFERENCE_METADATA_KEY, ContentBlock, Message, MessageRole,
    SESSION_HISTORY_SEED_METADATA_KEY,
};
use crate::runtime::token_counting::estimate_tokens;

// ---------------------------------------------------------------------------
// Structural constants (NOT tunable thresholds, so not snapshot fields): the
// end-of-summary marker, render labels, the verbatim-preservation system
// prompt, and the named tool-call field keys the structured artifact registry
// reads. Every numeric BUDGET threshold lives in the snapshot instead.
// ---------------------------------------------------------------------------

/// Sentinel after the running-summary block so a local model treats the summary
/// as reference DATA, not a chat turn to continue.
pub const END_OF_SUMMARY_MARKER: &str = "--- END OF CONTEXT SUMMARY — the message below is the current task; respond to it, not to the summary above ---";

/// Tool names whose call records a written or edited artifact. Compared by
/// normalised set membership on the structured tool-call name (not a text scan
/// of message content): a file-writing tool, in any language, is identified by
/// its registered name, which is a fixed runtime identifier.
pub const FILE_WRITE_TOOLS: &[&str] = &[
    "write",
    "edit",
    "appendfile",
    "createfile",
    "writefile",
    "finalizefile",
    "multiedit",
];

/// Argument keys (by NAME) that carry a written or edited file path.
pub const PATH_ARG_KEYS: &[&str] = &["path", "file_path", "filename", "file", "target_path"];

/// Argument keys (by NAME) that carry written file CONTENT.
pub const CONTENT_ARG_KEYS: &[&str] = &["content", "new_str", "new_string", "text", "body"];

/// Cap on how many files are pinned and how many characters of each content
/// snapshot are kept, so the registry block stays compact even on a huge
/// session. These shape the render, not a behavioural threshold an operator
/// tunes per tenant, so they are module constants.
pub const MAX_FILES: usize = 60;
pub const CONTENT_SNAPSHOT_MAX_CHARS: usize = 4000;

/// Per-block truncation caps applied ONLY when rendering a run's transcript as
/// TEXT INPUT for the summary fold. They bound how much of one tool call's
/// arguments, or one tool result, appears in the summarizer's source material,
/// so a single huge block cannot dominate the fold input. Like the two caps
/// above, they shape the serialized input string rather than a behavioural
/// threshold, so they are named module constants.
pub const SERIALIZE_TOOL_ARGS_MAX_CHARS: usize = 240;
pub const SERIALIZE_TOOL_RESULT_MAX_CHARS: usize = 600;

/// Verbatim-preservation, multilingual, section-structured summary system
/// prompt.
///
/// The heading order is fixed — constraints and decisions, then key facts and
/// identifiers, BEFORE artifacts — so verbose file content can never crowd out
/// the hard-to-recover prose constraints, and there is an explicit "shorten
/// artifacts first, never drop a constraint or identifier" rule for the plain
/// schema-less path some providers take. This prompt is the SOLE
/// semantic-extraction mechanism; the artifact registry already holds file
/// contents verbatim, so the summary keeps file entries terse on purpose.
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
    "not address the user.",
);

// ---------------------------------------------------------------------------
// Persistent artifacts
// ---------------------------------------------------------------------------

/// Structured file registry built ONLY from parsed tool-call arguments.
///
/// `files` is an ORDERED path list (first-seen order, de-duplicated);
/// `content` maps a path to the last verbatim content snapshot the agent wrote,
/// capped. No text scanning — pure structured field reads.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ArtifactLedger {
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub content: IndexMap<String, String>,
}

impl ArtifactLedger {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "files": self.files,
            "content": self.content,
        })
    }

    pub fn from_value(data: Option<&Value>) -> Self {
        let Some(data) = data.filter(|d| !d.is_null()) else {
            return Self::default();
        };
        let files = data
            .get("files")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(value_as_text).collect())
            .unwrap_or_default();
        let content = data
            .get("content")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .map(|(k, v)| (k.clone(), value_as_text(v)))
                    .collect()
            })
            .unwrap_or_default();
        Self { files, content }
    }
}

/// Render a JSON value the way the reference implementation's `str()` would.
fn value_as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        other => other.to_string(),
    }
}

/// The durable, per-session structured memory carried across runs.
///
/// `running_summary` is the iterative fold; `ledger` is the structured file
/// registry. `turn_index` counts how many runs have been folded in — zero means
/// a fresh memory, so seeding is a no-op and the single-run path is unchanged.
///
/// `cumulative_raw_tokens` is the running total of every folded run's RAW
/// message tokens, not the compressed summary size. It is the ACTUAL size of
/// the session history [`build_seed`] must carry, and the input the lazy-fold
/// gate ([`running_summary_needed`]) needs: the summary call may be skipped
/// ONLY while the whole raw session still fits in the seed's head and tail, so
/// the summary would never be read. Using the compressed summary's size as a
/// proxy under-summarises — a small summary stays below the threshold forever
/// while the raw history grows past the tail and is silently clipped. Rows
/// written before this field existed carry zero and then fold conservatively
/// until they exceed the threshold once, which errs toward summarising rather
/// than toward loss.
///
/// `stale_fold_count` counts consecutive folds that ATTEMPTED to update the
/// summary and did not move it. A refused reply and a reply that reproduces the
/// stored summary byte for byte are the same outcome from the session's point
/// of view, and both REPEAT: the next fold is handed the same previous summary
/// and the same kind of source, so it produces the same reply and fails the
/// same way. Nothing else in the system distinguishes that from a healthy
/// session — the run succeeds, the ledger advances, `turn_index` advances —
/// which is why the count is carried here rather than inferred. Zero means the
/// last attempt advanced the summary. Deliberate skips (the lazy-fold gate,
/// load shedding) are not attempts and must leave this untouched, so the
/// adapter that knows which kind of fold ran owns the increment.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionMemory {
    #[serde(default)]
    pub running_summary: String,
    #[serde(default)]
    pub ledger: ArtifactLedger,
    #[serde(default)]
    pub turn_index: i64,
    #[serde(default)]
    pub cumulative_raw_tokens: i64,
    #[serde(default)]
    pub stale_fold_count: i64,
}

impl SessionMemory {
    pub fn is_empty(&self) -> bool {
        self.turn_index == 0
            && self.running_summary.is_empty()
            && self.ledger.is_empty()
            && self.cumulative_raw_tokens == 0
    }

    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "running_summary": self.running_summary,
            "ledger": self.ledger.to_value(),
            "turn_index": self.turn_index,
            "cumulative_raw_tokens": self.cumulative_raw_tokens,
            "stale_fold_count": self.stale_fold_count,
        })
    }

    pub fn from_value(data: Option<&Value>) -> Self {
        let Some(data) = data.filter(|d| !d.is_null()) else {
            return Self::default();
        };
        Self {
            running_summary: data
                .get("running_summary")
                .filter(|v| !v.is_null())
                .map(value_as_text)
                .unwrap_or_default(),
            ledger: ArtifactLedger::from_value(data.get("ledger")),
            turn_index: data.get("turn_index").and_then(Value::as_i64).unwrap_or(0),
            cumulative_raw_tokens: data
                .get("cumulative_raw_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            stale_fold_count: data
                .get("stale_fold_count")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        }
    }
}

// ---------------------------------------------------------------------------
// Message token-counting and serialisation helpers (pure; no text matching)
// ---------------------------------------------------------------------------

/// Estimate the token cost of one message: text, tool blocks, reasoning.
///
/// Uses only the tokenizer — no content matching.
pub fn _message_tokens(message: &Message, rc: &RuntimeConstants) -> i64 {
    let mut parts: Vec<String> = Vec::new();
    for block in &message.content_blocks {
        match block {
            ContentBlock::Text { text, .. } => parts.push(text.clone()),
            ContentBlock::ToolUse {
                name,
                arguments_json,
                ..
            } => parts.push(format!("{name}({arguments_json})")),
            ContentBlock::ToolResult { content, .. } => parts.push(content.clone()),
            _ => {}
        }
    }
    if let Some(reasoning) = message.reasoning_content.as_ref() {
        parts.push(reasoning.clone());
    }
    estimate_tokens(&parts.join("\n"), rc)
}

fn truncate_chars(text: &str, max_chars: usize) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return None;
    }
    Some(chars[..max_chars].iter().collect())
}

/// Render a message as `[ROLE] text [calls Tool(args)] [tool result …]` for
/// summary INPUT, so the model treats it as source material rather than a chat
/// to continue. Tool results and arguments are length-capped by slicing, not by
/// matching.
pub fn _serialize_message(message: &Message) -> String {
    let role = message.role.as_str().to_uppercase();
    let mut pieces: Vec<String> = Vec::new();
    for block in &message.content_blocks {
        match block {
            ContentBlock::Text { text, .. } => {
                if !text.is_empty() {
                    pieces.push(text.clone());
                }
            }
            ContentBlock::ToolUse {
                name,
                arguments_json,
                ..
            } => {
                let args = match truncate_chars(arguments_json, SERIALIZE_TOOL_ARGS_MAX_CHARS) {
                    Some(head) => format!("{head} …"),
                    None => arguments_json.clone(),
                };
                pieces.push(format!("[calls {name}({args})]"));
            }
            ContentBlock::ToolResult { content, .. } => {
                let body = match truncate_chars(content, SERIALIZE_TOOL_RESULT_MAX_CHARS) {
                    Some(head) => format!("{head} …[truncated]"),
                    None => content.clone(),
                };
                pieces.push(format!("[tool result: {body}]"));
            }
            _ => {}
        }
    }
    let body = pieces
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!("[{role}] {body}").trim_end().to_string()
}

pub fn _serialize_turns(messages: &[Message]) -> String {
    messages
        .iter()
        .map(_serialize_message)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Build the running-summary fold USER message — the summary prompt body.
///
/// Returns the PREVIOUS SUMMARY-prefixed (when present) plus SOURCE MATERIAL
/// string the host feeds to [`SUMMARY_SYSTEM`] for one fold: the prior summary
/// is the previous summary and `run_messages` is the source to fold into it.
///
/// `run_messages` is the new session turns to summarise. In the steady state
/// that is THIS run's local turns only. On the ONE-TIME catch-up first fold of
/// a long session — the host crosses the lazy-fold threshold while the running
/// summary is still empty — the host passes the WHOLE un-summarised prior
/// history plus this run, so the early lazy-skipped turns are summarised before
/// they leave the raw tail. The label stays accurate for both cases.
///
/// Returns `None` when the source serialises to nothing, so the caller skips
/// the call and keeps the prior summary. The core owns this prompt assembly and
/// serialisation so the host, which makes the call, produces byte-identical
/// input regardless of where the call lives.
pub fn build_summary_user_message(prev_summary: &str, run_messages: &[Message]) -> Option<String> {
    let serialized = _serialize_turns(run_messages).trim().to_string();
    if serialized.is_empty() {
        return None;
    }
    let prefix = if prev_summary.is_empty() {
        String::new()
    } else {
        format!("PREVIOUS SUMMARY:\n{prev_summary}\n\n")
    };
    Some(format!(
        "{prefix}SOURCE MATERIAL (session transcript to fold in):\n{serialized}"
    ))
}

// ---------------------------------------------------------------------------
// Artifact registry — STRUCTURED tool-call field reads ONLY
// ---------------------------------------------------------------------------

/// Parse a tool call's arguments JSON into a map of structured field data.
///
/// JSON parsing is structured decoding, not text matching. A malformed payload
/// yields an empty map, so the call contributes nothing to the registry.
pub fn _parse_args(arguments_json: &str) -> serde_json::Map<String, Value> {
    match serde_json::from_str::<Value>(arguments_json) {
        Ok(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    }
}

/// The first named-key value present as a non-empty string.
///
/// A pure lookup by key, NOT a substring scan of any text.
pub fn _arg_by_keys(args: &serde_json::Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(Value::String(text)) = args.get(*key)
            && !text.is_empty()
        {
            return text.clone();
        }
    }
    String::new()
}

/// Identify a file-writing tool by its registered NAME — a fixed runtime
/// identifier — via normalised set membership, not a content scan.
pub fn _is_file_write_tool(name: &str) -> bool {
    let normalised: String = name
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect();
    FILE_WRITE_TOOLS.iter().any(|tool| {
        let tool_normalised: String = tool.chars().filter(|c| *c != '-' && *c != '_').collect();
        tool_normalised == normalised
    })
}

/// Build the file registry from a run's messages, folding into `base`.
///
/// Reads ONLY structured tool-call fields by named key: the path argument of a
/// file-writing tool call names the file, and the content argument is the
/// verbatim snapshot. Language-agnostic and heuristic-free — a path is a path
/// in any language, and message text is never scanned for filenames, headings
/// or symbols.
///
/// Order-preserving and de-duplicated; `content` keeps the LAST snapshot per
/// path (the agent's latest write wins), capped.
pub fn extract_artifacts(messages: &[Message], base: Option<&ArtifactLedger>) -> ArtifactLedger {
    let mut ledger = match base {
        Some(base) => base.clone(),
        None => ArtifactLedger::default(),
    };
    let mut seen: Vec<String> = ledger.files.clone();

    for message in messages {
        for block in &message.content_blocks {
            let ContentBlock::ToolUse {
                name,
                arguments_json,
                ..
            } = block
            else {
                continue;
            };
            if !_is_file_write_tool(name) {
                continue;
            }
            let args = _parse_args(arguments_json);
            let path_value = _arg_by_keys(&args, PATH_ARG_KEYS);
            if path_value.is_empty() {
                continue;
            }
            if !seen.contains(&path_value) && ledger.files.len() < MAX_FILES {
                seen.push(path_value.clone());
                ledger.files.push(path_value.clone());
            }
            if seen.contains(&path_value) {
                let content_value = _arg_by_keys(&args, CONTENT_ARG_KEYS);
                if !content_value.is_empty() {
                    let snapshot = truncate_chars(&content_value, CONTENT_SNAPSHOT_MAX_CHARS)
                        .unwrap_or(content_value);
                    ledger.content.insert(path_value.clone(), snapshot);
                }
            }
        }
    }

    ledger
}

/// Render the file registry verbatim as a compact, high-salience block.
pub fn render_ledger(ledger: &ArtifactLedger) -> String {
    if ledger.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        "ARTIFACT REGISTRY — files created/edited this session (verbatim, authoritative):"
            .to_string(),
    ];
    for path in &ledger.files {
        match ledger.content.get(path) {
            Some(snapshot) if !snapshot.is_empty() => {
                lines.push(format!("- {path}\n  current content:\n{snapshot}"));
            }
            _ => lines.push(format!("- {path}")),
        }
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// Running summary fold (UPDATE step) — delta-only
// ---------------------------------------------------------------------------

/// Outcome of a pure [`fold_run`] — assembly only.
///
/// `summary_updated` is true when the new summary text replaced the prior
/// running summary; false when the prior summary was kept because no new text
/// arrived (the host call was skipped, timed out, or failed — the host logs the
/// reason). The artifact ledger always updates and `turn_index` always advances
/// regardless.
#[derive(Debug, Clone, PartialEq)]
pub struct FoldResult {
    pub memory: SessionMemory,
    pub summary_updated: bool,
    pub notes: IndexMap<String, Value>,
}

/// Drift control: truncate the carried summary if it grew past the cap.
///
/// The NEXT fold is still delta-only (the summary is passed as previous
/// summary) — a recompute from raw would reintroduce quadratic cost and
/// non-monotonic fidelity. Only the carried artifact is capped, so it cannot
/// itself overflow.
pub fn _cap_running_summary(summary: &str, rc: &RuntimeConstants) -> String {
    let cap = rc.session_memory_running_summary_token_cap;
    if cap <= 0 {
        return summary.to_string();
    }
    if estimate_tokens(summary, rc) <= cap {
        return summary.to_string();
    }
    // Truncate by characters proportionally to the token overshoot, preserving
    // the head, where the structured original ask and decisions live.
    let current = estimate_tokens(summary, rc).max(1);
    let chars: Vec<char> = summary.chars().collect();
    // In i128: the cap comes from the snapshot and has no upper bound, and the
    // reference multiplies Python ints.
    let keep_chars = (chars.len() as i128 * i128::from(cap) / i128::from(current)).max(1);
    let keep_chars = usize::try_from(keep_chars)
        .unwrap_or(usize::MAX)
        .min(chars.len());
    chars[..keep_chars]
        .iter()
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Fold ONE finished run's messages into `memory` (the UPDATE step) — pure.
///
/// Pure assembly: the core does NOT call a model client. The host computes the
/// delta running summary by awaiting its provider directly on its event loop
/// under a timeout, so a timeout cancels the awaitable cleanly and the provider
/// releases its inflight slot through its normal cancellation path, with no
/// worker thread and no leaked slot. The ALREADY-COMPUTED summary text — or
/// `None` when the call was skipped, timed out, failed, or produced nothing —
/// is passed in here.
///
/// The core then updates the structured artifact ledger (free and
/// deterministic), sets the running summary to the new text or keeps the prior
/// one when there is none (never crash the run, no drift) with the drift cap
/// applied, accumulates THIS run's RAW message tokens into
/// `cumulative_raw_tokens` (the actual session size the lazy-fold gate reads,
/// not the compressed summary size, which would under-summarise), and advances
/// `turn_index` so a seed stays valid.
///
/// Returns a NEW [`SessionMemory`]; the input is not mutated.
pub fn fold_run(
    memory: &SessionMemory,
    run_messages: &[Message],
    new_summary_text: Option<&str>,
    rc: &RuntimeConstants,
) -> FoldResult {
    let new_ledger = extract_artifacts(run_messages, Some(&memory.ledger));

    let mut running = memory.running_summary.clone();
    let mut summary_updated = false;
    let candidate = new_summary_text.unwrap_or("").trim().to_string();
    if !candidate.is_empty() {
        running = _cap_running_summary(&candidate, rc);
        summary_updated = true;
    }
    // else: no new summary (skipped / timed out / failed / empty) — keep the
    // prior summary intact, so there is no drift; the registry update and the
    // turn advance still land.

    let run_tokens = estimate_messages_tokens(run_messages, rc);
    let ledger_files = new_ledger.files.len();
    let new_memory = SessionMemory {
        running_summary: running.clone(),
        ledger: new_ledger,
        turn_index: memory.turn_index.saturating_add(1),
        cumulative_raw_tokens: memory.cumulative_raw_tokens.saturating_add(run_tokens),
        stale_fold_count: 0,
    };
    let mut notes: IndexMap<String, Value> = IndexMap::new();
    notes.insert("folded_messages".into(), Value::from(run_messages.len()));
    notes.insert("ledger_files".into(), Value::from(ledger_files));
    notes.insert(
        "running_summary_tokens".into(),
        Value::from(estimate_tokens(&running, rc)),
    );
    notes.insert(
        "cumulative_raw_tokens".into(),
        Value::from(new_memory.cumulative_raw_tokens),
    );
    FoldResult {
        memory: new_memory,
        summary_updated,
        notes,
    }
}

// ---------------------------------------------------------------------------
// Lazy fold: only summarise once the session outgrows the raw tail
// ---------------------------------------------------------------------------

/// Token threshold above which a session needs the running summary.
///
/// Below this, the whole prior history still fits in [`build_seed`]'s raw tail,
/// so the running summary would never be used and the fold can skip the call.
///
/// When `session_memory_fold_min_tokens` is positive it is used verbatim as an
/// operator override; otherwise the threshold is DERIVED from the same tail
/// budget [`build_seed`] will hand the next run, so the lazy gate and the seed
/// assembly agree by construction. Pure: no I/O, no provider.
pub fn summary_fold_threshold_tokens(seed_budget: i64, rc: &RuntimeConstants) -> i64 {
    let explicit = rc.session_memory_fold_min_tokens;
    if explicit > 0 {
        return explicit;
    }
    (seed_budget.max(0) as f64 * rc.session_memory_tail_budget_fraction) as i64
}

/// Whether the running-summary fold is needed for this session.
///
/// `cumulative_session_tokens` MUST be the ACTUAL cumulative RAW token size of
/// the whole session AFTER this run is folded in, not a proxy derived from the
/// compressed running summary. A compressed summary can represent many times
/// its own size in source: using it as the proxy keeps short subsequent runs
/// below the threshold forever, so the fold is skipped while the RAW history
/// grows past [`build_seed`]'s tail and is silently clipped — later runs'
/// content is then permanently lost.
///
/// While the raw cumulative does not exceed
/// [`summary_fold_threshold_tokens`] — the tail budget [`build_seed`] will
/// carry — the verbatim raw tail still covers the entire history, so the
/// summary is dead weight and the host skips the call. Once it exceeds the
/// threshold the fold ALWAYS runs, so nothing is evicted unsummarised.
pub fn running_summary_needed(
    cumulative_session_tokens: i64,
    seed_budget: i64,
    rc: &RuntimeConstants,
) -> bool {
    cumulative_session_tokens > summary_fold_threshold_tokens(seed_budget, rc)
}

/// Sum the estimated token cost of a message sequence — tokenizer only.
///
/// Exposed so the host can size the cumulative prior session for the lazy-fold
/// gate without re-implementing the per-message estimator.
pub fn estimate_messages_tokens(messages: &[Message], rc: &RuntimeConstants) -> i64 {
    messages
        .iter()
        .map(|m| _message_tokens(m, rc))
        .fold(0, i64::saturating_add)
}

/// Bound the ONE-TIME catch-up fold's SOURCE MATERIAL to a token budget — pure.
///
/// The catch-up first fold summarises the WHOLE un-summarised prior history
/// plus this run, so early lazy-skipped facts are preserved before they leave
/// the raw tail. At the default-threshold crossover the source is bounded in
/// practice, but an operator setting a HIGH `session_memory_fold_min_tokens`
/// can make the crossover fire when the prior history is large — and an
/// unbounded source would produce a very large summary input and a slow or
/// truncated call.
///
/// This caps the source to `budget_tokens` by keeping BOTH ends and dropping
/// only the MIDDLE: the OLDEST head turns, most likely to hold unstated early
/// constraints and identifiers that exist nowhere else, AND the most RECENT
/// turns, this run's freshest content. When the middle is dropped a single
/// explicit gap marker is inserted so the model knows the transcript is not
/// contiguous; the registry and the raw tail still cover the in-between turns
/// elsewhere. Half the budget is reserved for each end; if the head alone fits
/// within the full budget the whole list is returned unchanged.
///
/// A budget of zero or less means "no bound" and the input comes back
/// unchanged, so a misconfigured budget never silently discards history.
pub fn bound_catchup_source(
    messages: &[Message],
    budget_tokens: i64,
    rc: &RuntimeConstants,
) -> Vec<Message> {
    let msgs = messages.to_vec();
    if budget_tokens <= 0 {
        return msgs;
    }
    if estimate_messages_tokens(&msgs, rc) <= budget_tokens {
        return msgs;
    }

    let half = (budget_tokens / 2).max(1);
    // Oldest head turns, growing forward until half the budget is used.
    let mut head: Vec<Message> = Vec::new();
    let mut used = 0i64;
    for message in &msgs {
        let t = _message_tokens(message, rc);
        if used.saturating_add(t) > half && !head.is_empty() {
            break;
        }
        head.push(message.clone());
        used = used.saturating_add(t);
    }
    // Most-recent turns, growing backward until the REMAINING budget is used.
    let remaining = (budget_tokens - used).max(0);
    let tail = _tail_by_budget(&msgs[head.len()..], remaining, rc);

    if tail.is_empty() {
        return head;
    }
    let gap = Message {
        role: MessageRole::User,
        content_blocks: vec![ContentBlock::text_block(
            "[… earlier middle turns omitted from this summary source to fit the catch-up \
             budget; their files are in the artifact registry and recent turns are in the raw \
             tail …]",
        )],
        reasoning_content: None,
        created_at: crate::contracts::types::utc_now(),
        metadata: IndexMap::new(),
    };
    let mut out = head;
    out.push(gap);
    out.extend(tail);
    out
}

// ---------------------------------------------------------------------------
// Seed assembly (SEED step): head + summary + ledger + recent raw tail
// ---------------------------------------------------------------------------

/// Keep the newest messages until `budget_tokens` is reached, then repair the
/// tool-pair boundary so the tail never opens on an orphan tool result, which
/// a provider would reject. Token budgeting plus a role check on the boundary
/// message — no content text matching.
pub fn _tail_by_budget(
    messages: &[Message],
    budget_tokens: i64,
    rc: &RuntimeConstants,
) -> Vec<Message> {
    let mut tail: Vec<Message> = Vec::new();
    let mut used = 0i64;
    for message in messages.iter().rev() {
        let t = _message_tokens(message, rc);
        if used.saturating_add(t) > budget_tokens && !tail.is_empty() {
            break;
        }
        tail.push(message.clone());
        used = used.saturating_add(t);
    }
    tail.reverse();
    // Don't open the tail on an orphan tool-role result.
    while tail.first().map(|m| m.role) == Some(MessageRole::Tool) {
        tail.remove(0);
    }
    tail
}

/// Tag a message as a seeded prior-run turn, so finalization and compaction
/// treat it as a seed: excluded from re-persistence, protected from the Tier-2
/// collapse, skipped by the first-user-turn guard.
pub fn _tag_seeded(message: &Message) -> Message {
    let mut tagged = message.clone();
    tagged.metadata.insert(
        SESSION_HISTORY_SEED_METADATA_KEY.to_string(),
        Value::Bool(true),
    );
    tagged
}

/// Dual-tag a synthetic seed block as BOTH a seeded prior-run turn AND a
/// runtime reference block.
///
/// The running-summary and artifact-ledger blocks are large user-role text
/// messages synthesised by [`build_seed`]; they are NOT the user's original
/// task. With ONLY the seed tag they were permanently immovable once seeded
/// into a live run — Tier-1 sheds only tool-role results or reference-tagged
/// blocks, and Tier-2 skips seed-tagged turns, so on a file-heavy session these
/// blocks consumed window budget with no shed path.
///
/// Carrying BOTH keys: the seed key keeps the host finalization filter
/// excluding them from re-persistence and keeps Tier-2 from collapsing them
/// into an UNtagged `<compacted-turn>`, which would defeat that filter; the
/// reference key opens the Tier-1 reference-shed path, so a block over the
/// truncation threshold is blobbed to a recoverable placeholder rather than
/// staying immovable.
///
/// Only the synthetic summary and ledger blocks are dual-tagged — never the
/// protected head, whose original task must stay verbatim.
pub fn _tag_seeded_reference(message: &Message) -> Message {
    let mut tagged = message.clone();
    tagged.metadata.insert(
        SESSION_HISTORY_SEED_METADATA_KEY.to_string(),
        Value::Bool(true),
    );
    tagged.metadata.insert(
        COMPACTION_REFERENCE_METADATA_KEY.to_string(),
        Value::Bool(true),
    );
    tagged
}

fn text_message(text: String) -> Message {
    Message {
        role: MessageRole::User,
        content_blocks: vec![ContentBlock::text_block(text)],
        reasoning_content: None,
        created_at: crate::contracts::types::utc_now(),
        metadata: IndexMap::new(),
    }
}

pub fn _summary_message(running_summary: &str) -> Message {
    let body = format!(
        "[Running session summary — built incrementally across prior runs]\n{running_summary}\n\n{END_OF_SUMMARY_MARKER}"
    );
    // Dual-tag (seed + reference) so Tier-1 can shed this large block under
    // budget pressure while Tier-2 still protects it from lossy summarisation.
    _tag_seeded_reference(&text_message(body))
}

pub fn _ledger_message(ledger_text: &str) -> Message {
    // Dual-tag (seed + reference): on a file-heavy session the registry block
    // can grow large, and Tier-1 must be able to blob-shed it rather than
    // leaving it permanently immovable in the window.
    _tag_seeded_reference(&text_message(ledger_text.to_string()))
}

/// Assemble the structured-memory seed to PREPEND before the new task.
///
/// The ordering puts high-salience anchors at the edges:
///
/// ```text
/// [head (verbatim original task / system)]
/// [running summary block + end-of-summary marker]
/// [pinned file registry block]     <- near the task, at the bottom edge
/// [recent raw tail (token-budgeted, tool-pair-safe)]
/// ```
///
/// Every seeded message carries the seed tag, so the host finalization mirror
/// excludes it from re-persistence — no exponential growth, no prior-run
/// mis-attribution — and compaction protects the new task and the seeded turns.
///
/// A NO-OP when the memory is empty AND there is no tail to carry, returning an
/// empty list so a session's FIRST run is byte-identical to a cold start.
///
/// `budget` is the token budget for the seed. The recent raw tail gets
/// `session_memory_tail_budget_fraction` of it; the head, summary and registry
/// carry the rest, bounded by their own caps.
pub fn build_seed(
    memory: &SessionMemory,
    recent_tail: &[Message],
    head: &[Message],
    budget: i64,
    rc: &RuntimeConstants,
) -> Vec<Message> {
    if memory.is_empty() && recent_tail.is_empty() {
        return Vec::new();
    }

    let head_limit = rc.session_memory_head_protect_messages.max(0) as usize;
    let head_messages: Vec<Message> = head.iter().take(head_limit).map(_tag_seeded).collect();

    let mut summary_block: Vec<Message> = Vec::new();
    if !memory.running_summary.trim().is_empty() {
        summary_block.push(_summary_message(memory.running_summary.trim()));
    }

    let mut ledger_block: Vec<Message> = Vec::new();
    let ledger_text = render_ledger(&memory.ledger);
    if !ledger_text.is_empty() {
        ledger_block.push(_ledger_message(&ledger_text));
    }

    let head_tokens: i64 = head_messages
        .iter()
        .map(|m| _message_tokens(m, rc))
        .fold(0, i64::saturating_add);
    let summary_tokens: i64 = summary_block
        .iter()
        .map(|m| _message_tokens(m, rc))
        .fold(0, i64::saturating_add);
    let ledger_tokens: i64 = ledger_block
        .iter()
        .map(|m| _message_tokens(m, rc))
        .fold(0, i64::saturating_add);

    let mut tail_budget = (budget as f64 * rc.session_memory_tail_budget_fraction) as i64;
    // Never let the fixed blocks plus the tail exceed the total budget: clamp
    // the tail to whatever remains after the bounded head, summary and ledger.
    let remaining = budget
        .saturating_sub(head_tokens)
        .saturating_sub(summary_tokens)
        .saturating_sub(ledger_tokens)
        .max(0);
    tail_budget = if remaining != 0 {
        tail_budget.min(remaining)
    } else {
        0
    };
    let tail: Vec<Message> = _tail_by_budget(recent_tail, tail_budget, rc)
        .iter()
        .map(_tag_seeded)
        .collect();

    let mut out = head_messages;
    out.extend(summary_block);
    out.extend(ledger_block);
    out.extend(tail);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc() -> RuntimeConstants {
        RuntimeConstants::default()
    }

    fn user(text: &str) -> Message {
        text_message(text.to_string())
    }

    fn write_call(name: &str, args: &str) -> Message {
        Message {
            role: MessageRole::Assistant,
            content_blocks: vec![ContentBlock::ToolUse {
                tool_call_id: "t".into(),
                name: name.into(),
                arguments_json: args.into(),
            }],
            reasoning_content: None,
            created_at: crate::contracts::types::utc_now(),
            metadata: IndexMap::new(),
        }
    }

    #[test]
    fn a_file_write_tool_is_recognised_by_its_normalised_name() {
        for name in ["Write", "write_file", "Multi-Edit", "AppendFile"] {
            assert!(_is_file_write_tool(name), "{name}");
        }
        assert!(!_is_file_write_tool("Read"));
        assert!(!_is_file_write_tool("bash"));
    }

    #[test]
    fn the_registry_keeps_first_seen_order_and_the_latest_snapshot() {
        let messages = vec![
            write_call("Write", r#"{"path": "a.py", "content": "one"}"#),
            write_call("Write", r#"{"path": "b.py", "content": "two"}"#),
            write_call("Edit", r#"{"file_path": "a.py", "new_str": "three"}"#),
        ];
        let ledger = extract_artifacts(&messages, None);
        assert_eq!(ledger.files, vec!["a.py".to_string(), "b.py".to_string()]);
        assert_eq!(ledger.content["a.py"], "three");
        assert_eq!(ledger.content["b.py"], "two");
    }

    #[test]
    fn a_malformed_argument_payload_contributes_nothing() {
        let ledger = extract_artifacts(&[write_call("Write", "{not json")], None);
        assert!(ledger.is_empty());
    }

    #[test]
    fn the_registry_renders_every_path_and_its_snapshot() {
        let mut ledger = ArtifactLedger::default();
        ledger.files.push("a.py".into());
        ledger.files.push("b.py".into());
        ledger.content.insert("a.py".into(), "x = 1".into());
        let rendered = render_ledger(&ledger);
        assert!(rendered.contains("- a.py\n  current content:\nx = 1"));
        assert!(rendered.contains("- b.py"));
        assert_eq!(render_ledger(&ArtifactLedger::default()), "");
    }

    #[test]
    fn the_summary_prompt_carries_the_prior_summary_only_when_there_is_one() {
        let messages = vec![user("hello")];
        let without = build_summary_user_message("", &messages).expect("prompt");
        assert!(without.starts_with("SOURCE MATERIAL"));
        let with = build_summary_user_message("PRIOR", &messages).expect("prompt");
        assert!(with.starts_with("PREVIOUS SUMMARY:\nPRIOR\n\n"));
        assert!(build_summary_user_message("PRIOR", &[]).is_none());
    }

    #[test]
    fn folding_keeps_the_prior_summary_when_no_new_text_arrives() {
        let rc = rc();
        let memory = SessionMemory {
            running_summary: "PRIOR".into(),
            ..Default::default()
        };
        let folded = fold_run(&memory, &[user("hello")], None, &rc);
        assert!(!folded.summary_updated);
        assert_eq!(folded.memory.running_summary, "PRIOR");
        assert_eq!(folded.memory.turn_index, 1);
        assert!(folded.memory.cumulative_raw_tokens > 0);

        let updated = fold_run(&memory, &[user("hello")], Some("  NEW  "), &rc);
        assert!(updated.summary_updated);
        assert_eq!(updated.memory.running_summary, "NEW");
    }

    #[test]
    fn the_carried_summary_is_capped_when_it_outgrows_its_budget() {
        let mut rc = rc();
        rc.session_memory_running_summary_token_cap = 10;
        let long = "fact ".repeat(500);
        let capped = _cap_running_summary(&long, &rc);
        assert!(capped.len() < long.len());
        assert!(long.starts_with(capped.trim_end()));
    }

    #[test]
    fn the_lazy_gate_reads_the_raw_cumulative_against_the_tail_budget() {
        let mut rc = rc();
        rc.session_memory_fold_min_tokens = 0;
        let threshold = summary_fold_threshold_tokens(1_000, &rc);
        assert_eq!(
            threshold,
            (1_000f64 * rc.session_memory_tail_budget_fraction) as i64
        );
        assert!(running_summary_needed(threshold + 1, 1_000, &rc));
        assert!(!running_summary_needed(threshold, 1_000, &rc));

        rc.session_memory_fold_min_tokens = 42;
        assert_eq!(summary_fold_threshold_tokens(1_000, &rc), 42);
    }

    #[test]
    fn the_seed_is_empty_for_a_fresh_memory_with_no_tail() {
        let rc = rc();
        assert!(build_seed(&SessionMemory::default(), &[], &[user("task")], 1_000, &rc).is_empty());
    }

    #[test]
    fn the_seed_dual_tags_the_summary_and_registry_blocks() {
        let rc = rc();
        let mut ledger = ArtifactLedger::default();
        ledger.files.push("a.py".into());
        let memory = SessionMemory {
            running_summary: "DECISION: port 8080.".into(),
            ledger,
            turn_index: 3,
            ..Default::default()
        };
        let seed = build_seed(&memory, &[], &[user("ORIGINAL TASK")], 40_000, &rc);
        assert_eq!(seed.len(), 3);
        assert_eq!(seed[0].text(), "ORIGINAL TASK");
        assert_eq!(
            seed[0].metadata.get(SESSION_HISTORY_SEED_METADATA_KEY),
            Some(&Value::Bool(true))
        );
        assert_eq!(
            seed[0].metadata.get(COMPACTION_REFERENCE_METADATA_KEY),
            None
        );
        for synthetic in &seed[1..] {
            assert_eq!(
                synthetic.metadata.get(SESSION_HISTORY_SEED_METADATA_KEY),
                Some(&Value::Bool(true))
            );
            assert_eq!(
                synthetic.metadata.get(COMPACTION_REFERENCE_METADATA_KEY),
                Some(&Value::Bool(true))
            );
        }
        assert!(seed[1].text().contains(END_OF_SUMMARY_MARKER));
        assert!(seed[2].text().starts_with("ARTIFACT REGISTRY"));
    }

    #[test]
    fn the_tail_never_opens_on_an_orphan_tool_result() {
        let rc = rc();
        let mut result = user("result body");
        result.role = MessageRole::Tool;
        result.content_blocks = vec![ContentBlock::ToolResult {
            tool_call_id: "t".into(),
            content: "body".into(),
            is_error: false,
            metadata: IndexMap::new(),
        }];
        let tail = _tail_by_budget(&[result, user("after")], 10_000, &rc);
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].text(), "after");
    }

    #[test]
    fn the_catchup_source_keeps_both_ends_and_marks_the_gap() {
        let rc = rc();
        let messages: Vec<Message> = (0..40)
            .map(|i| user(&format!("turn {i} {}", "x".repeat(400))))
            .collect();
        let bounded = bound_catchup_source(&messages, 200, &rc);
        assert!(bounded.len() < messages.len());
        assert!(
            bounded
                .iter()
                .any(|m| m.text().starts_with("[… earlier middle turns omitted"))
        );
        assert_eq!(bounded[0].text(), messages[0].text());
        assert_eq!(
            bounded.last().expect("tail").text(),
            messages.last().expect("tail").text()
        );
        assert_eq!(
            bound_catchup_source(&messages, 0, &rc).len(),
            messages.len()
        );
    }

    #[test]
    fn a_memory_round_trips_through_its_serialised_form() {
        let mut ledger = ArtifactLedger::default();
        ledger.files.push("a.py".into());
        ledger.content.insert("a.py".into(), "x".into());
        let memory = SessionMemory {
            running_summary: "S".into(),
            ledger,
            turn_index: 2,
            cumulative_raw_tokens: 99,
            stale_fold_count: 1,
        };
        let restored = SessionMemory::from_value(Some(&memory.to_value()));
        assert_eq!(restored, memory);
        assert_eq!(SessionMemory::from_value(None), SessionMemory::default());
    }
}
