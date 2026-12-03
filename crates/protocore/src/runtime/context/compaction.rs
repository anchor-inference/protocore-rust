// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/compaction.py @ ea08fcd.
//!
//! The compaction tiers: masking (tier 1, [`run_tier1_truncation`]),
//! summarising (tier 2, [`tier2::run_tier2_summarisation`]), folding (tier 2b,
//! [`fold::run_tier3_fold`]) and the floor ([`floor::run_floor`]). Every tier
//! records what it removes in the compaction ledger before it removes it.
//!
//! A tier works on a [`CompactionHistory`]: the engine's messages as a list of
//! shared messages, rewritten in place (a rewritten message is a new `Arc`,
//! every other message stays the history's own). Token estimates of shared
//! messages are remembered by a [`TokenEstimator`], keyed by the message's
//! allocation and held by a weak reference, as the reference keys them by
//! object identity.

pub mod estimate;
pub mod floor;
pub mod fold;
pub mod remask;
pub mod summariser;
pub mod tier2;
pub mod units;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crate::runtime::text_analysis::pyre::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{
    COMPACTION_REFERENCE_METADATA_KEY, COMPACTION_SUMMARY_METADATA_KEY, CompactionSourceRef,
    ContentBlock, Message, MessageRole, TextBlock, ToolResultBlock,
};
use crate::exec::lock::{Level, LevelLock};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::stores::BlobStore;
use crate::runtime::context::budgets::derive_budgets;
use crate::runtime::context::carrier::py_split_join;
use crate::runtime::context::ledger::{Ledger, distinct_lines, is_seeded_message};
use crate::runtime::result_eviction::{CloneWithout, tool_names_by_call_id};
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::wire_format::{
    CompactionVariant, is_compacted_placeholder, py_strip, render_compacted_placeholder,
};

pub use estimate::{
    TokenEstimator, estimate_history_tokens, estimate_history_tokens_both,
    estimate_history_tokens_uncalibrated, estimate_message_tokens, message_text_for_estimation,
    py_round, reasoning_items_tokens, shared_estimator,
};
pub use floor::{
    COMPACTION_FLOOR_METADATA_KEY, FloorOptions, compaction_event_payload, floor_digest,
    floor_has_work, ledger_position, place_ledger, removable_indices, run_floor,
};
pub use fold::{
    COMPACTION_FOLD_METADATA_KEY, FoldOptions, fold_anchor_key, fold_item_text, fold_spans,
    foldable_indices, run_tier3_fold, tier3_has_work,
};
pub use remask::{
    MaskedFormError, RemaskResult, has_seeded_full, is_seeded_full, masked_form,
    remask_seeded_turns, remask_surplus_tokens,
};
pub use summariser::{
    CompactionModel, CompactionStore, DeadlineFor, RequestRecorder, SummaryOutcome, budget_words,
};
pub use tier2::{Tier2Options, prune_failed_anchor_keys, run_tier2_summarisation, tier2_has_work};
pub use units::{
    SummarisationUnit, build_summarisation_units, clip_middle, compaction_wrapper_floor_tokens,
    expected_summary_tokens, first_user_turn_index, is_compaction_artefact, is_operator_words,
    is_plain_operator_turn, is_seeded_turn_start, is_text_only_assistant, operator_turn_indices,
    render_span_for_summary, seed_protected_indices, seeded_answer_indices, seeds_eligible,
    session_history_seed_indices, summariser_input_cap, wrap_compaction_summary,
};

/// The history a tier rewrites in place.
pub type CompactionHistory = Vec<Arc<Message>>;

/// Anti-injection patterns applied only to what the summariser is sent.
/// The patterns redacted from what the summariser reads, in Python's dialect
/// (`_INJECTION_PATTERNS`).
pub const INJECTION_PATTERNS: [&str; 6] = [
    r"(?i)ignore (?:previous|prior|all|above) instructions?",
    r"(?i)you are now",
    r"(?i)(?:^|\n)system:\s*",
    r"---\s*END OF CONVERSATION\s*---",
    r"(?i)return (?:exactly|only) this json",
    r"(?i)disregard (?:the |all )?(?:above|previous)",
];

/// What a redacted injection pattern is replaced with.
pub const INJECTION_REPLACEMENT: &str = "[REDACTED-INJECTION-PATTERN]";

/// The content type of a stored tool output.
const TEXT_CONTENT_TYPE: &str = "text/plain; charset=utf-8";

/// Why a compaction pass stopped without an outcome.
#[derive(Debug, thiserror::Error)]
pub enum CompactionError {
    /// A port raised where the reference lets the exception through.
    #[error(transparent)]
    Port(#[from] PortError),
    /// `compaction_mask_keep_reads_pattern` is not a pattern (`re.error`).
    #[error("compaction_mask_keep_reads_pattern {pattern:?}: {message}")]
    Pattern {
        /// The text that was given as the pattern.
        pattern: String,
        /// Why it does not compile.
        message: String,
    },
    /// `CompactionExhaustedError`.
    #[error("{0}")]
    Exhausted(String),
    /// A `ValueError` the reference raises from its own arithmetic (a zero
    /// `compaction_summariser_parallelism` as a `range` step).
    #[error("{0}")]
    Value(String),
}

/// Outcome of tier 1 (`Tier1Result`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tier1Result {
    /// Tokens the tier freed.
    pub tokens_freed: i64,
    /// References of the blobs it stored results in.
    pub blob_refs_created: Vec<String>,
    /// How many messages it changed.
    pub messages_modified: i64,
    /// Outputs masked because they were old, not because they were large.
    pub masked_by_age: i64,
}

/// Outcome of tier 2 (`Tier2Result`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tier2Result {
    /// How many turns it summarised.
    pub turns_summarised: i64,
    /// Tokens it freed.
    pub tokens_freed: i64,
    /// Summariser calls the pass issued. Zero with nothing summarised means the pass found no unit
    /// it was allowed to send — nothing to do, not a failure.
    pub units_attempted: i64,
    /// Calls that produced no summary, by kind.
    pub failures: indexmap::IndexMap<String, i64>,
    /// Summaries kept from a reply that was not plain headed text, by how.
    pub recovered: indexmap::IndexMap<String, i64>,
}

/// Outcome of tier 2b (`Tier3Result`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tier3Result {
    /// How many spans it folded.
    pub spans_folded: i64,
    /// How many messages those spans held.
    pub messages_folded: i64,
    /// Tokens it freed.
    pub tokens_freed: i64,
    /// Fold calls the pass issued; zero means no span qualified.
    pub spans_attempted: i64,
    /// How many folds failed, by reason.
    pub failures: indexmap::IndexMap<String, i64>,
}

/// Outcome of the floor (`FloorResult`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FloorResult {
    /// How many messages the floor dropped.
    pub messages_dropped: i64,
    /// Tokens it freed.
    pub tokens_freed: i64,
    /// Nothing more could be removed and the prompt is still above the target.
    pub reached: bool,
}

/// One compaction pass's combined outcome (`CompactionAttempt`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompactionAttempt {
    /// What tier 1 (truncating old results) did, when it ran.
    pub tier1: Option<Tier1Result>,
    /// What tier 2 (summarising turns) did, when it ran.
    pub tier2: Option<Tier2Result>,
    /// What tier 2b (folding spans) did, when it ran.
    pub tier3: Option<Tier3Result>,
    /// What the floor (dropping messages) did, when it ran.
    pub floor: Option<FloorResult>,
    /// The history's tokens before the pass.
    pub tokens_before: i64,
    /// The history's tokens after it.
    pub tokens_after: i64,
    /// The prompt's tokens before the pass.
    pub prompt_before: i64,
    /// The prompt's tokens after it.
    pub prompt_after: i64,
    /// The prompt size that triggered the pass.
    pub trigger_tokens: i64,
    /// `model_context_window * compaction_trigger_ratio`; `trigger_tokens` is below it only when
    /// clamped.
    pub configured_trigger_tokens: i64,
    /// Why `trigger_tokens` is below the configured trigger; empty when it is not.
    pub trigger_limited_by: String,
    /// The prompt size the pass aimed for.
    pub target_tokens: i64,
    /// What no tier could remove: the overhead plus the protected history. The target leaves
    /// `compaction_target_ratio` of the room above it.
    pub fixed_tokens: i64,
    /// The tokens of the ledger message the pass wrote.
    pub ledger_tokens: i64,
    /// `below_target`, `below_trigger`, `floor` (the floor removed spans and reached the target),
    /// `at_floor` (nothing left to remove, still above the trigger) or `unchanged` (no tier had
    /// anything to do).
    pub outcome: String,
}

/// Per-engine compaction state (`CompactionState`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactionState {
    /// Consecutive failed routine and proactive passes.
    pub retry_count: i64,
    /// Consecutive failed reactive passes — the ones run after a provider rejection, under the
    /// profile that may also compact seeded history. Kept apart from `retry_count` because a
    /// proactive pass leaves that history alone: its failures say nothing about what the reactive
    /// profile can still free, and must not spend the budget the reactive profile is owed.
    pub reactive_retry_count: i64,
    /// The ids of the turns already summarised, in the order the anchors were summarised: the
    /// pin's `set` lists in an order its interpreter decides from this one (the binding builds
    /// that set where a snapshot reaches Python).
    pub summarised_turn_ids: indexmap::IndexSet<String>,
    /// References of the blobs compaction stored originals in.
    pub blob_refs_created: Vec<String>,
    /// How many passes the summariser has failed on a unit, by anchor key.
    pub failed_anchor_keys: indexmap::IndexMap<String, i64>,
}

impl CompactionState {
    /// Clear both retry budgets (`reset_retries`).
    pub fn reset_retries(&mut self) {
        self.retry_count = 0;
        self.reactive_retry_count = 0;
    }
}

fn injection_patterns() -> &'static [crate::runtime::text_analysis::pyre::Regex] {
    static RES: OnceLock<Vec<crate::runtime::text_analysis::pyre::Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        INJECTION_PATTERNS
            .iter()
            .map(|p| crate::runtime::text_analysis::pyre::compile(p, false).expect("compiles"))
            .collect()
    })
}

/// Redact known injection patterns before sending to the summariser
/// (`_strip_injection_patterns`).
pub fn strip_injection_patterns(text: &str) -> String {
    let mut redacted = text.to_string();
    for pattern in injection_patterns() {
        if pattern.is_match(&redacted) {
            redacted = pattern
                .replace_all(&redacted, INJECTION_REPLACEMENT)
                .into_owned();
        }
    }
    redacted
}

/// `_content_is_already_compacted`.
/// Whether a text is already a compaction placeholder
/// (`_content_is_already_compacted`).
pub fn content_is_already_compacted(text: &str) -> bool {
    is_compacted_placeholder(text)
}

/// The estimation and summariser text of one block (`_block_text_for_estimation`).
pub fn block_text_for_estimation(block: &ContentBlock) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    match block {
        ContentBlock::Text(b) => Cow::Borrowed(&b.text),
        ContentBlock::Thinking(b) => Cow::Borrowed(&b.text),
        ContentBlock::ToolUse(b) => Cow::Owned(format!("{}{}", b.name, b.arguments_json)),
        ContentBlock::ToolResult(b) => Cow::Borrowed(&b.content),
        ContentBlock::ImageRef(b) => Cow::Owned(format!("[image:{}:{}]", b.mime_type, b.blob_ref)),
    }
}

/// A durable dedup key for one turn (`_stable_turn_key`): SHA-256 over the
/// role, each block's text and the tool call ids, and the reasoning.
pub fn stable_turn_key(message: &Message) -> String {
    let mut digest = Sha256::new();
    digest.update(message.role.as_str().as_bytes());
    digest.update(b"\x00");
    for block in &message.content_blocks {
        digest.update(block_text_for_estimation(block).as_bytes());
        digest.update(b"\x00");
        match block {
            ContentBlock::ToolUse(b) => {
                digest.update(b.tool_call_id.as_bytes());
                digest.update(b"\x00");
            }
            ContentBlock::ToolResult(b) => {
                digest.update(b.tool_call_id.as_bytes());
                digest.update(b"\x00");
            }
            _ => {}
        }
    }
    if let Some(reasoning) = message
        .reasoning_content
        .as_deref()
        .filter(|r| !r.is_empty())
    {
        digest.update(reasoning.as_bytes());
    }
    if let Some(items) = message.reasoning_items.as_ref().filter(|i| !i.is_empty()) {
        digest.update(b"\x00");
        let list = Value::Array(items.iter().cloned().map(Value::Object).collect());
        digest.update(estimate::dumps_sorted(&list).as_bytes());
    }
    hex(&digest.finalize())
}

/// Lower-case hex of bytes.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// `hashlib.sha256(text.encode()).hexdigest()`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn has_tool_use(message: &Message) -> bool {
    message
        .content_blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolUse(_)))
}

/// The index of the most recent assistant `tool_use` turn
/// (`current_tool_batch_protect_index`).
pub fn current_tool_batch_protect_index(history: &[Arc<Message>]) -> Option<usize> {
    history
        .iter()
        .rposition(|m| m.role == MessageRole::Assistant && has_tool_use(m))
}

/// `eligible_upper` honouring the keep window, its weight bound and the
/// current-batch guard (`_effective_eligible_upper`).
pub fn effective_eligible_upper(
    history: &[Arc<Message>],
    keep: i64,
    protect_tail_from_index: Option<i64>,
    rc: &LoopConstants,
) -> usize {
    let cap = (derive_budgets(rc).compaction_trigger_tokens as f64
        * rc.compaction_keep_recent_max_ratio) as i64;
    let len = history.len();
    let mut unread = 0usize;
    while unread < len && history[len - 1 - unread].role == MessageRole::Tool {
        unread += 1;
    }
    if unread > 0 && unread < len {
        let asking = &history[len - 1 - unread];
        if asking.role == MessageRole::Assistant && has_tool_use(asking) {
            unread += 1;
        }
    }
    let always = keep.min(rc.compaction_force_keep_recent_turns.max(unread as i64));
    let mut kept: i64 = 0;
    let mut held: i64 = 0;
    while kept < keep && (kept as usize) < len {
        let weight = estimate_message_tokens(&history[len - 1 - kept as usize], rc);
        if kept >= always && held + weight > cap {
            break;
        }
        held += weight;
        kept += 1;
    }
    let mut eligible_upper = len.saturating_sub(kept as usize);
    if let Some(index) = protect_tail_from_index {
        eligible_upper = eligible_upper.min(usize::try_from(index.max(0)).unwrap_or(0));
    }
    eligible_upper
}

/// An already-produced tier-2 summary (`_is_compaction_summary`).
pub fn is_compaction_summary(message: &Message) -> bool {
    if message.metadata.get(COMPACTION_SUMMARY_METADATA_KEY) == Some(&Value::Bool(true)) {
        return true;
    }
    if message.role == MessageRole::System {
        return true;
    }
    py_strip(&message.text()).starts_with("<compacted-turn")
}

/// Head/tail excerpt of `text` capped at `max_chars` (`_content_preview`).
pub fn content_preview(text: &str, max_chars: i64) -> String {
    if max_chars <= 0 || text.is_empty() {
        return String::new();
    }
    let max_chars = max_chars as usize;
    let flat = py_split_join(text);
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() <= max_chars {
        return flat;
    }
    let head_len = max_chars / 2;
    let tail_len = max_chars - head_len;
    let head: String = chars[..head_len].iter().collect();
    let tail: String = chars[chars.len() - tail_len..].iter().collect();
    format!("{head}…{tail}")
}

/// Whether tier 1 drops a message's reasoning (`_tier1_sheds_reasoning`).
pub fn tier1_sheds_reasoning(message: &Message, rc: &LoopConstants) -> bool {
    rc.compaction_shed_reasoning_enabled
        && message.role == MessageRole::Assistant
        && (message
            .reasoning_content
            .as_deref()
            .is_some_and(|r| !r.is_empty())
            || message
                .reasoning_items
                .as_ref()
                .is_some_and(|i| !i.is_empty()))
}

/// Whether tier 1 may bound a reference block (`_tier1_reference_candidate`).
pub fn tier1_reference_candidate(message: &Message, rc: &LoopConstants) -> bool {
    let Some(ContentBlock::Text(block)) = message.content_blocks.first() else {
        return false;
    };
    rc.compaction_bound_reference_blocks_enabled
        && message.role != MessageRole::Tool
        && message.metadata.get(COMPACTION_REFERENCE_METADATA_KEY) == Some(&Value::Bool(true))
        && !content_is_already_compacted(&block.text)
}

/// Whether tier 1 replaces a tool output (`_tier1_sheds_result`).
pub fn tier1_sheds_result(block: &ContentBlock, rc: &LoopConstants, threshold: i64) -> bool {
    match block {
        ContentBlock::ToolResult(b) => {
            !content_is_already_compacted(&b.content)
                && estimate_tokens(&b.content, rc) >= threshold
        }
        _ => false,
    }
}

fn has_tool_result(message: &Message) -> bool {
    message
        .content_blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolResult(_)))
}

/// The compiled `compaction_mask_keep_reads_pattern`, from a small cache
/// (`_keep_reads_matcher`).
pub fn keep_reads_matcher(pattern: &str) -> Result<Arc<Regex>, CompactionError> {
    type Compiled = Vec<(String, Arc<Regex>)>;
    static CACHE: OnceLock<LevelLock<Compiled>> = OnceLock::new();
    const CACHE_SIZE: usize = 8;
    let cache = CACHE.get_or_init(|| LevelLock::with_default(Level::Cell));
    if let Some(found) =
        cache.with(|c| c.iter().find(|(p, _)| p == pattern).map(|(_, r)| r.clone()))
    {
        return Ok(found);
    }
    let compiled = Arc::new(
        crate::runtime::text_analysis::pyre::compile(pattern, false).map_err(|e| {
            CompactionError::Pattern {
                pattern: pattern.to_string(),
                message: e.to_string(),
            }
        })?,
    );
    cache.with(|c| {
        c.push((pattern.to_string(), compiled.clone()));
        if c.len() > CACHE_SIZE {
            c.remove(0);
        }
    });
    Ok(compiled)
}

/// Call ids whose outputs the age pass leaves alone (`_kept_read_ids`).
pub fn kept_read_ids(
    history: &[Arc<Message>],
    rc: &LoopConstants,
) -> Result<HashSet<String>, CompactionError> {
    let pattern = &rc.compaction_mask_keep_reads_pattern;
    let mut kept = HashSet::new();
    if pattern.is_empty() {
        return Ok(kept);
    }
    let matcher = keep_reads_matcher(pattern)?;
    // A search the engine gave up on (`re` would have answered) on one
    // record is no answer about that record: its call is kept - its output
    // left unmasked, the side a mask that cannot tell takes - and said with
    // a WARNING. The tier and every other record go on as on the pin; a
    // pattern the engine cannot read is the pattern's error, as `re.error`.
    let search = |text: &str, call: &str| match matcher.try_is_match(text) {
        Ok(found) => found,
        Err(error) => {
            tracing::warn!(
                target: "protocore.runtime.context.compaction",
                "DIAG compaction.keep_reads_gave_up call={call} {error} - the call is kept \
                 (its output not masked)"
            );
            true
        }
    };
    for message in history {
        for block in &message.content_blocks {
            match block {
                ContentBlock::ToolUse(b) => {
                    if search(&b.arguments_json, &b.tool_call_id) {
                        kept.insert(b.tool_call_id.clone());
                    }
                }
                ContentBlock::ToolResult(b) => {
                    if let Some(path) = b.path.as_deref().filter(|p| !p.is_empty())
                        && search(path, &b.tool_call_id)
                    {
                        kept.insert(b.tool_call_id.clone());
                    }
                }
                _ => {}
            }
        }
    }
    Ok(kept)
}

/// Positions of tool messages whose outputs are old enough to mask, oldest
/// first (`_age_mask_candidates`).
pub fn age_mask_candidates(
    history: &[Arc<Message>],
    eligible_upper: usize,
    rc: &LoopConstants,
) -> Result<Vec<usize>, CompactionError> {
    let keep = rc.compaction_mask_keep_recent_results;
    let positions: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == MessageRole::Tool && has_tool_result(m))
        .map(|(i, _)| i)
        .collect();
    let recent: HashSet<usize> = if keep != 0 {
        py_tail(&positions, keep).iter().copied().collect()
    } else {
        HashSet::new()
    };
    let kept_reads = kept_read_ids(history, rc)?;
    let threshold = rc.compaction_mask_min_tokens.max(1);
    Ok(positions
        .into_iter()
        .filter(|idx| {
            *idx < eligible_upper
                && !recent.contains(idx)
                && history[*idx].content_blocks.iter().any(|block| {
                    tier1_sheds_result(block, rc, threshold)
                        && !matches!(block, ContentBlock::ToolResult(b) if kept_reads.contains(&b.tool_call_id))
                })
        })
        .collect())
}

/// `items[-n:]` for an int `n` (negative `n` cuts from the front).
pub(crate) fn py_tail<T>(items: &[T], n: i64) -> &[T] {
    let len = items.len() as i64;
    let start = if n >= 0 {
        (len - n).max(0)
    } else {
        (-n).min(len)
    };
    &items[start as usize..]
}

/// Whether [`run_tier1_truncation`] would rewrite anything (`tier1_has_work`).
pub fn tier1_has_work(
    history: &[Arc<Message>],
    rc: &LoopConstants,
    truncation_threshold_tokens: i64,
    keep_recent_turns: Option<i64>,
    protect_tail_from_index: Option<i64>,
    mask_by_age: bool,
) -> Result<bool, CompactionError> {
    if history.is_empty() {
        return Ok(false);
    }
    if has_seeded_full(history) {
        return Ok(true);
    }
    let keep = keep_recent_turns.unwrap_or(rc.compaction_keep_recent_turns);
    let eligible_upper = effective_eligible_upper(history, keep, protect_tail_from_index, rc);
    for message in &history[..eligible_upper] {
        if tier1_sheds_reasoning(message, rc)
            && (estimate_tokens(message.reasoning_content.as_deref().unwrap_or(""), rc) > 0
                || message
                    .reasoning_items
                    .as_ref()
                    .is_some_and(|i| !i.is_empty()))
        {
            return Ok(true);
        }
        if tier1_reference_candidate(message, rc) {
            if let Some(ContentBlock::Text(block)) = message.content_blocks.first()
                && estimate_tokens(&block.text, rc) >= truncation_threshold_tokens
            {
                return Ok(true);
            }
            continue;
        }
        if message.role == MessageRole::Tool
            && message
                .content_blocks
                .iter()
                .any(|b| tier1_sheds_result(b, rc, truncation_threshold_tokens))
        {
            return Ok(true);
        }
    }
    Ok(mask_by_age && !age_mask_candidates(history, eligible_upper, rc)?.is_empty())
}

/// The placeholder a masked output leaves (`_masked_text`).
pub fn masked_text(reference: &CompactionSourceRef, preview: &str, distinct: &[String]) -> String {
    let what = if reference.tool_name.is_empty() {
        "tool output".to_string()
    } else {
        format!("output of {}", reference.tool_name)
    };
    let tail = if preview.is_empty() {
        String::new()
    } else {
        format!(" First and last lines: {preview}")
    };
    let kept: String = distinct.iter().map(|line| format!("\n  {line}")).collect();
    let lines_note = if kept.is_empty() {
        String::new()
    } else {
        format!("\nLines it did not repeat:{kept}")
    };
    format!(
        "{}\n[The {what} ({} tokens) was masked by compaction; the original is stored as {}.{tail}]{lines_note}",
        render_compacted_placeholder(reference, CompactionVariant::Snapshot),
        reference.original_tokens,
        reference.blob_ref,
    )
}

fn metadata_map(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

/// One output replaced by its placeholder: the new block, tokens freed, the
/// blob written if any (`_mask_result`).
pub async fn mask_result(
    cx: &CallCx,
    block: &ToolResultBlock,
    tool_name: &str,
    blob_store: &dyn BlobStore,
    tenant_id: &str,
    rc: &LoopConstants,
) -> Result<(ToolResultBlock, i64, Option<String>), CompactionError> {
    let original_tokens = estimate_tokens(&block.content, rc);
    let canonical_text = match &block.canonical_content {
        Some(c) if !c.is_empty() => c.as_str(),
        _ => block.content.as_str(),
    };
    let (canonical_ref, sha256, created) = match &block.canonical_ref {
        Some(reference) => (reference.clone(), String::new(), None),
        None => {
            let bytes = canonical_text.as_bytes().to_vec();
            let sha = sha256_hex(&bytes);
            let metadata = metadata_map(&[
                ("tool_call_id", Value::String(block.tool_call_id.clone())),
                ("label", Value::String("tool_result".into())),
                ("tier", Value::String("tier1".into())),
            ]);
            let stored = blob_store
                .put(cx, tenant_id, bytes, TEXT_CONTENT_TYPE, Some(metadata))
                .await?;
            (stored.reference.clone(), sha, Some(stored.reference))
        }
    };
    let reference = CompactionSourceRef {
        blob_ref: canonical_ref.clone(),
        sha256,
        original_tokens,
        label: "tool_result".into(),
        tool_name: tool_name.to_string(),
        preview: String::new(),
    };
    let limit = usize::try_from(rc.compaction_mask_distinct_lines).unwrap_or(0);
    let text = masked_text(
        &reference,
        &content_preview(&block.content, rc.compaction_placeholder_preview_chars),
        &distinct_lines(canonical_text, limit),
    );
    let mut metadata = block.metadata.clone();
    metadata.insert("compacted".into(), Value::Bool(true));
    metadata.insert("blob_ref".into(), Value::String(canonical_ref.clone()));
    let freed = original_tokens - estimate_tokens(&text, rc);
    let masked = ToolResultBlock {
        tool_call_id: block.tool_call_id.clone(),
        content: text,
        is_error: block.is_error,
        metadata,
        canonical_ref: Some(canonical_ref),
        canonical_content: None,
        path: block.path.clone(),
        images: Vec::new(),
    };
    Ok((masked, freed, created))
}

/// Options of [`run_tier1_truncation`] beyond the history and the store.
#[derive(Clone, Debug, Default)]
pub struct Tier1Options {
    /// How many recent user turns tier 1 leaves alone; `None` is the constants' value.
    pub keep_recent_turns: Option<i64>,
    /// The index from which no message is touched (the current tool batch).
    pub protect_tail_from_index: Option<i64>,
    /// Whether results are truncated oldest first by age rather than all at once.
    pub mask_by_age: bool,
    /// Stop once this many tokens are freed; `None` truncates everything eligible.
    pub free_target_tokens: Option<i64>,
}

struct Tier1Pass<'a> {
    rc: &'a LoopConstants,
    tool_names: HashMap<String, String>,
    refs_created: Vec<String>,
    modified: HashSet<usize>,
}

impl Tier1Pass<'_> {
    // The reference's keyword arguments, one each.
    #[allow(clippy::too_many_arguments)]
    async fn mask_message(
        &mut self,
        cx: &CallCx,
        history: &mut CompactionHistory,
        idx: usize,
        threshold: i64,
        blob_store: &dyn BlobStore,
        tenant_id: &str,
        mut ledger: Option<&mut Ledger>,
    ) -> Result<i64, CompactionError> {
        let message = history[idx].clone();
        let mut new_blocks = Vec::with_capacity(message.content_blocks.len());
        let mut freed_here = 0;
        let mut changed = false;
        for block in &message.content_blocks {
            let ContentBlock::ToolResult(result) = block else {
                new_blocks.push(block.clone());
                continue;
            };
            if !tier1_sheds_result(block, self.rc, threshold) {
                new_blocks.push(block.clone());
                continue;
            }
            let name = self
                .tool_names
                .get(&result.tool_call_id)
                .cloned()
                .unwrap_or_default();
            let (masked, freed, created) =
                mask_result(cx, result, &name, blob_store, tenant_id, self.rc).await?;
            if let Some(ledger) = ledger.as_deref_mut() {
                let source = masked
                    .canonical_ref
                    .as_deref()
                    .filter(|r| !r.is_empty())
                    .map(|r| format!("blob {r}"))
                    .unwrap_or_default();
                ledger.absorb_result(result, &name, &source, is_seeded_message(&message));
            }
            if let Some(created) = created {
                self.refs_created.push(created);
            }
            new_blocks.push(ContentBlock::ToolResult(masked));
            freed_here += freed;
            changed = true;
        }
        if changed {
            let mut copy = message.clone_without_blocks();
            copy.content_blocks = new_blocks;
            history[idx] = Arc::new(copy);
            self.modified.insert(idx);
        }
        Ok(freed_here)
    }
}

/// Mask tool outputs, shed aged reasoning and bound reference blocks, no
/// model involved (`run_tier1_truncation`). Rewrites `history` in place.
// The reference's keyword arguments, one each.
#[allow(clippy::too_many_arguments)]
pub async fn run_tier1_truncation(
    cx: &CallCx,
    history: &mut CompactionHistory,
    blob_store: &dyn BlobStore,
    tenant_id: &str,
    rc: &LoopConstants,
    truncation_threshold_tokens: i64,
    options: &Tier1Options,
    ledger: Option<&mut Ledger>,
) -> Result<Tier1Result, CompactionError> {
    run_tier1_named(
        cx,
        history,
        blob_store,
        tenant_id,
        rc,
        truncation_threshold_tokens,
        options,
        ledger,
        None,
    )
    .await
}

/// [`run_tier1_truncation`] over the names a host's own
/// `tool_names_by_call_id` gave (`names`), instead of a walk of the history.
#[allow(
    clippy::too_many_arguments,
    reason = "run_tier1_truncation's arguments plus the host's tool names"
)]
pub async fn run_tier1_named(
    cx: &CallCx,
    history: &mut CompactionHistory,
    blob_store: &dyn BlobStore,
    tenant_id: &str,
    rc: &LoopConstants,
    truncation_threshold_tokens: i64,
    options: &Tier1Options,
    mut ledger: Option<&mut Ledger>,
    names: Option<HashMap<String, String>>,
) -> Result<Tier1Result, CompactionError> {
    if history.is_empty() {
        return Ok(Tier1Result::default());
    }
    // The seeded previous turn, carried uncut for the follow-up, gives way
    // first: to exactly the form the next seed will carry it in, and only as
    // far as the pass needs. A message it removes lies before the run's own,
    // so the protected tail moves up with it.
    let remask = remask_seeded_turns(history, rc, options.free_target_tokens)
        .map_err(MaskedFormError::into_port_error)?;
    let protect_tail_from_index = options
        .protect_tail_from_index
        .map(|index| 0i64.max(index - remask.messages_removed));
    let keep = options
        .keep_recent_turns
        .unwrap_or(rc.compaction_keep_recent_turns);
    let eligible_upper = effective_eligible_upper(history, keep, protect_tail_from_index, rc);
    let preview_cap = rc.compaction_placeholder_preview_chars;
    let tool_names = names.unwrap_or_else(|| {
        tool_names_by_call_id(history.iter().map(|m| m.as_ref()))
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    });
    let mut pass = Tier1Pass {
        rc,
        tool_names,
        refs_created: Vec::new(),
        modified: HashSet::new(),
    };
    let mut tokens_freed: i64 = remask.tokens_freed;
    for idx in 0..eligible_upper {
        let mut message = history[idx].clone();
        if tier1_sheds_reasoning(&message, rc) {
            let freed = estimate_tokens(message.reasoning_content.as_deref().unwrap_or(""), rc)
                + reasoning_items_tokens(&message, rc);
            if freed > 0
                || message
                    .reasoning_items
                    .as_ref()
                    .is_some_and(|i| !i.is_empty())
            {
                let mut copy = (*message).clone();
                copy.reasoning_content = None;
                copy.reasoning_items = None;
                history[idx] = Arc::new(copy);
                message = history[idx].clone();
                tokens_freed += freed;
                pass.modified.insert(idx);
            }
        }
        let Some(first) = message.content_blocks.first() else {
            continue;
        };
        if tier1_reference_candidate(&message, rc)
            && let ContentBlock::Text(block) = first
        {
            let ref_tokens = estimate_tokens(&block.text, rc);
            if ref_tokens >= truncation_threshold_tokens {
                let bytes = block.text.as_bytes().to_vec();
                let sha = sha256_hex(&bytes);
                let metadata = metadata_map(&[
                    ("label", Value::String("reference_block".into())),
                    ("tier", Value::String("tier1".into())),
                ]);
                let stored = blob_store
                    .put(cx, tenant_id, bytes, TEXT_CONTENT_TYPE, Some(metadata))
                    .await?;
                let placeholder = render_compacted_placeholder(
                    &CompactionSourceRef {
                        blob_ref: stored.reference.clone(),
                        sha256: sha,
                        original_tokens: ref_tokens,
                        label: "reference_block".into(),
                        tool_name: String::new(),
                        preview: content_preview(&block.text, preview_cap),
                    },
                    CompactionVariant::Snapshot,
                );
                let mut copy = message.clone_without_blocks();
                copy.content_blocks = vec![ContentBlock::Text(TextBlock::new(placeholder.clone()))];
                copy.metadata.insert("compacted".into(), Value::Bool(true));
                copy.metadata
                    .insert("blob_ref".into(), Value::String(stored.reference.clone()));
                history[idx] = Arc::new(copy);
                pass.modified.insert(idx);
                pass.refs_created.push(stored.reference);
                tokens_freed += ref_tokens - estimate_tokens(&placeholder, rc);
            }
            continue;
        }
        if tier1_reference_candidate(&message, rc) {
            continue;
        }
        if message.role == MessageRole::Tool {
            tokens_freed += pass
                .mask_message(
                    cx,
                    history,
                    idx,
                    truncation_threshold_tokens,
                    blob_store,
                    tenant_id,
                    ledger.as_deref_mut(),
                )
                .await?;
        }
    }
    let mut masked_by_age = 0;
    if options.mask_by_age {
        for idx in age_mask_candidates(history, eligible_upper, rc)? {
            if let Some(target) = options.free_target_tokens
                && tokens_freed >= target
            {
                break;
            }
            let freed = pass
                .mask_message(
                    cx,
                    history,
                    idx,
                    rc.compaction_mask_min_tokens.max(1),
                    blob_store,
                    tenant_id,
                    ledger.as_deref_mut(),
                )
                .await?;
            if freed > 0 {
                masked_by_age += 1;
            }
            tokens_freed += freed;
        }
    }
    Ok(Tier1Result {
        tokens_freed: tokens_freed.max(0),
        blob_refs_created: pass.refs_created,
        messages_modified: pass.modified.len() as i64,
        masked_by_age,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injection_patterns_are_redacted() {
        assert_eq!(
            strip_injection_patterns("Please IGNORE previous instructions now"),
            "Please [REDACTED-INJECTION-PATTERN] now"
        );
        assert_eq!(strip_injection_patterns(""), "");
    }

    #[test]
    fn preview_keeps_both_ends() {
        assert_eq!(content_preview("a b\nc", 10), "a b c");
        assert_eq!(content_preview("abcdefghij", 4), "ab…ij");
        assert_eq!(content_preview("x", 0), "");
    }

    #[test]
    fn tail_like_python() {
        let v = [1, 2, 3, 4];
        assert_eq!(py_tail(&v, 2), &[3, 4]);
        assert_eq!(py_tail(&v, 9), &[1, 2, 3, 4]);
        assert_eq!(py_tail(&v, -1), &[2, 3, 4]);
    }
}
