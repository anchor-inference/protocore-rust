// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tier 2b: folding runs of old summaries and old operator turns into one
//! summary each (`compaction.py:2364-2744` @ 0e80b0c).

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, OnceLock};

use serde_json::{Value, json};

use super::summariser::{
    CompactionModel, CompactionStore, Exchange, FOLD_REQUEST_LINE, Member, Rendezvous,
    SummaryOutcome, budget_words, prompt_context, run_summariser_met, store_originals,
};
use super::tier2::{batch_starts, gather_outcomes};
use super::units::{
    clip_middle, compaction_reference_indices, first_user_turn_index, flag_true, has_tool_result,
    is_compaction_artefact, is_operator_words, is_plain_operator_turn, is_seeded_turn_start,
    operator_turn_indices, rebuild, seed_protected_indices, seeds_eligible, summariser_input_cap,
};
use super::{
    CompactionError, CompactionHistory, CompactionState, Tier3Result, effective_eligible_upper,
    estimate_message_tokens, is_compaction_summary, py_tail, sha256_hex, stable_turn_key,
    strip_injection_patterns,
};
use crate::contracts::runtime_constants::{LoopConstants, SharedLoopConstants};
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::types::{
    Message, MessageRole, SESSION_HISTORY_SEED_METADATA_KEY, SYNTHETIC_RECOVERY_METADATA_KEY,
};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::runtime::context::carrier::summary_output_budget;
use crate::runtime::context::ledger::{Ledger, is_ledger};
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::wire_format::py_strip;

/// On a fold summary: how many messages it stands for, and how many were
/// the operator's (`COMPACTION_FOLD_METADATA_KEY`).
pub const COMPACTION_FOLD_METADATA_KEY: &str = "protocore.compaction_fold";
/// How many hex digits of the members' digest name a fold.
pub(crate) const FOLD_KEY_HEX_CHARS: usize = 16;
/// The separator a fold item costs on top of its text (`_bounded_span`).
const FOLD_ITEM_SEPARATOR_TOKENS: i64 = 2;
/// A bounded span keeps at least this many members (`_bounded_span`).
const FOLD_MIN_BOUNDED_MEMBERS: usize = 2;

/// Options of the fold beyond the history, the model and the state.
#[derive(Clone, Debug, Default)]
pub struct FoldOptions {
    /// How many recent user turns the fold leaves alone; `None` is the constants' value.
    pub keep_recent_turns: Option<i64>,
    /// The index from which no message is folded.
    pub protect_tail_from_index: Option<i64>,
    /// Whether turns seeded from earlier runs may be folded too.
    pub compact_seeded_history: bool,
    /// How many of the newest seeded turns a routine pass leaves whole while
    /// it takes the rest first; `None` takes none.
    pub seeds_first_keep_turns: Option<i64>,
}

/// Positions the fold may consolidate (`_foldable_indices`).
pub fn foldable_indices(
    history: &[Arc<Message>],
    eligible_upper: usize,
    rc: &LoopConstants,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
) -> HashSet<usize> {
    let first_user = if rc.compaction_protect_first_user_turn {
        first_user_turn_index(history)
    } else {
        None
    };
    let keep = rc.compaction_fold_keep_operator_turns;
    let operators = operator_turn_indices(history);
    let mut protected: HashSet<usize> = if keep != 0 {
        py_tail(&operators, keep).iter().copied().collect()
    } else {
        HashSet::new()
    };
    protected.extend(compaction_reference_indices(history));
    protected.extend(seed_protected_indices(
        history,
        compact_seeded_history,
        seeds_first_keep_turns,
    ));
    let seeds_eligible = seeds_eligible(compact_seeded_history, seeds_first_keep_turns);
    let is_foldable = |message: &Message| {
        if is_compaction_summary(message) || is_plain_operator_turn(message) {
            return true;
        }
        // The ledger is recorded by code and must stay verbatim.
        seeds_eligible
            && !is_ledger(message)
            && message.role == MessageRole::User
            && flag_true(message, SESSION_HISTORY_SEED_METADATA_KEY)
            && !flag_true(message, SYNTHETIC_RECOVERY_METADATA_KEY)
            && !has_tool_result(message)
    };
    (0..eligible_upper.min(history.len()))
        .filter(|idx| {
            Some(*idx) != first_user && !protected.contains(idx) && is_foldable(&history[*idx])
        })
        .collect()
}

/// Contiguous runs `[start, end)` of foldable messages worth a call
/// (`_fold_spans`).
pub fn fold_spans(
    history: &[Arc<Message>],
    eligible_upper: usize,
    rc: &LoopConstants,
    compact_seeded_history: bool,
    seeds_first_keep_turns: Option<i64>,
) -> Vec<(usize, usize)> {
    let foldable = foldable_indices(
        history,
        eligible_upper,
        rc,
        compact_seeded_history,
        seeds_first_keep_turns,
    );
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    let mut span_is_seeded = false;
    let close = |spans: &mut Vec<(usize, usize)>, start: usize, end: usize| {
        if (end - start) as i64 >= rc.compaction_fold_min_messages {
            let tokens: i64 = (start..end)
                .map(|j| estimate_message_tokens(&history[j], rc))
                .sum();
            if tokens >= rc.compaction_fold_min_tokens {
                spans.push((start, end));
            }
        }
    };
    for idx in 0..=history.len() {
        if foldable.contains(&idx) {
            // A foldable index is below the length: the run is closed at `len`.
            let is_seeded = history
                .get(idx)
                .is_some_and(|m| flag_true(m, SESSION_HISTORY_SEED_METADATA_KEY));
            match start {
                None => {
                    start = Some(idx);
                    span_is_seeded = is_seeded;
                }
                Some(s) if is_seeded != span_is_seeded => {
                    close(&mut spans, s, idx);
                    start = Some(idx);
                    span_is_seeded = is_seeded;
                }
                Some(_) => {}
            }
            continue;
        }
        if let Some(s) = start.take() {
            close(&mut spans, s, idx);
        }
    }
    if seeds_first_keep_turns.is_some() && !compact_seeded_history {
        let seeded =
            |span: &(usize, usize)| flag_true(&history[span.0], SESSION_HISTORY_SEED_METADATA_KEY);
        spans = spans
            .iter()
            .copied()
            .filter(|span| seeded(span))
            .chain(spans.iter().copied().filter(|span| !seeded(span)))
            .collect();
    }
    spans
}

fn compacted_turn_open() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\A<compacted-turn[^>]*>").expect("compiles"))
}

/// One span member as the fold prompt shows it (`_fold_item_text`).
pub fn fold_item_text(message: &Message) -> String {
    let full = message.text();
    let text = py_strip(&full);
    if is_compaction_summary(message) {
        let opened = compacted_turn_open().replace(text, "");
        let inner_owned = opened
            .strip_suffix("</compacted-turn>")
            .unwrap_or(&opened)
            .to_string();
        let mut inner = py_strip(&inner_owned).to_string();
        if inner.starts_with("[Compacted context:") {
            inner = match inner.split_once('\n') {
                Some((_, rest)) => rest.to_string(),
                None => String::new(),
            };
        }
        return format!("[earlier summary]\n{}", py_strip(&inner));
    }
    if flag_true(message, SESSION_HISTORY_SEED_METADATA_KEY) && !is_seeded_turn_start(message) {
        return format!("[earlier session turn]\n{text}");
    }
    if flag_true(message, SESSION_HISTORY_SEED_METADATA_KEY) {
        // A question from an earlier run is not an instruction of this one.
        return format!("[operator said, earlier run]\n{text}");
    }
    format!("[operator said]\n{text}")
}

/// A durable id for a span, from its members (`_fold_anchor_key`).
pub fn fold_anchor_key<'m>(members: impl IntoIterator<Item = &'m Message>) -> String {
    let joined = members
        .into_iter()
        .map(stable_turn_key)
        .collect::<Vec<_>>()
        .join("|");
    let digest = sha256_hex(joined.as_bytes());
    format!("fold-{}", &digest[..FOLD_KEY_HEX_CHARS])
}

/// The end of the longest prefix of `[start, end)` the summariser may be
/// shown whole (`_bounded_span`).
pub fn bounded_span(
    history: &[Arc<Message>],
    start: usize,
    end: usize,
    rc: &LoopConstants,
) -> usize {
    let cap = summariser_input_cap(rc);
    let mut spent = 0;
    for (idx, message) in history.iter().enumerate().take(end).skip(start) {
        let cost = estimate_tokens(&fold_item_text(message), rc) + FOLD_ITEM_SEPARATOR_TOKENS;
        if spent + cost > cap && idx - start >= FOLD_MIN_BOUNDED_MEMBERS {
            return idx;
        }
        spent += cost;
    }
    end
}

/// Fold one run into a single summary (`_fold_span`).
pub async fn fold_span(
    cx: &CallCx,
    model: &CompactionModel,
    store: &CompactionStore,
    rc: &LoopConstants,
    members: &[Arc<Message>],
    seed_only: bool,
) -> Result<SummaryOutcome, PortError> {
    fold_span_met(cx, model, store, rc, members, seed_only, None).await
}

/// [`fold_span`] as one span of a batch.
pub(crate) async fn fold_span_met(
    cx: &CallCx,
    model: &CompactionModel,
    store: &CompactionStore,
    rc: &LoopConstants,
    members: &[Arc<Message>],
    seed_only: bool,
    meeting: Option<Member>,
) -> Result<SummaryOutcome, PortError> {
    let anchor_key = fold_anchor_key(members.iter().map(|m| m.as_ref()));
    let before_tokens: i64 = members.iter().map(|m| estimate_message_tokens(m, rc)).sum();
    let operator_count = members.iter().filter(|m| is_operator_words(m)).count();
    let material = members
        .iter()
        .map(|m| strip_injection_patterns(&fold_item_text(m)))
        .collect::<Vec<_>>()
        .join("\n\n");
    let material = clip_middle(&material, summariser_input_cap(rc), rc);
    let budget = summary_output_budget(before_tokens, rc, rc.compaction_fold_max_output_tokens);
    let system_prompt = model.prompts().render(
        cx,
        "compaction_fold_summary",
        Some(&prompt_context(&[
            ("budget_words", Value::from(budget_words(budget))),
            ("item_count", Value::from(members.len())),
            ("operator_count", Value::from(operator_count)),
        ])),
    )?;
    let pointer = store_originals(cx, members, store, &format!("fold {anchor_key}")).await?;
    let mut outcome = run_summariser_met(
        cx,
        model,
        rc,
        Exchange {
            system_prompt,
            material,
            request_line: FOLD_REQUEST_LINE,
            anchor_key: anchor_key.clone(),
            unit_label: format!("fold of {} messages", members.len()),
            before_tokens,
            budget_tokens: budget,
            kind: "fold",
            messages_count: members.len(),
            pointer,
        },
        meeting,
    )
    .await?;
    if let Some(replacement) = outcome.replacement.as_mut() {
        replacement.metadata.insert(
            COMPACTION_FOLD_METADATA_KEY.into(),
            json!({"messages": members.len(), "operator_turns": operator_count}),
        );
        if seed_only {
            replacement
                .metadata
                .insert(SESSION_HISTORY_SEED_METADATA_KEY.into(), Value::Bool(true));
        }
    }
    Ok(outcome)
}

fn fold_branch(
    cx: CallCx,
    model: Arc<CompactionModel>,
    store: Arc<CompactionStore>,
    rc: Arc<LoopConstants>,
    members: Vec<Arc<Message>>,
    seed_only: bool,
    meeting: Member,
) -> futures::future::BoxFuture<'static, Result<SummaryOutcome, PortError>> {
    Box::pin(async move {
        fold_span_met(&cx, &model, &store, &rc, &members, seed_only, Some(meeting)).await
    })
}

/// Whether [`run_tier3_fold`] would find a span (`tier3_has_work`).
pub fn tier3_has_work(history: &[Arc<Message>], rc: &LoopConstants, options: &FoldOptions) -> bool {
    if history.is_empty()
        || !rc.compaction_fold_enabled
        || rc.compaction_fold_max_spans_per_pass < 1
    {
        return false;
    }
    let keep = options
        .keep_recent_turns
        .unwrap_or(rc.compaction_keep_recent_turns);
    let eligible_upper =
        effective_eligible_upper(history, keep, options.protect_tail_from_index, rc);
    if eligible_upper == 0 {
        return false;
    }
    !fold_spans(
        history,
        eligible_upper,
        rc,
        options.compact_seeded_history,
        options.seeds_first_keep_turns,
    )
    .is_empty()
}

/// `list[:n]` for an int `n`.
fn py_head<T>(items: &[T], n: i64) -> &[T] {
    let len = items.len() as i64;
    let end = if n >= 0 { n.min(len) } else { (len + n).max(0) };
    &items[..end as usize]
}

/// Fold runs of old summaries and operator turns into one summary each
/// (`run_tier3_fold`). Rewrites `history` in place.
#[allow(clippy::too_many_arguments)]
pub async fn run_tier3_fold(
    cx: &CallCx,
    history: &mut CompactionHistory,
    model: &CompactionModel,
    state: &mut CompactionState,
    rc: &SharedLoopConstants,
    options: &FoldOptions,
    store: &CompactionStore,
    mut ledger: Option<&mut Ledger>,
    roles: &ToolRoleMap,
) -> Result<Tier3Result, CompactionError> {
    if history.is_empty() || !rc.compaction_fold_enabled {
        return Ok(Tier3Result::default());
    }
    let keep = options
        .keep_recent_turns
        .unwrap_or(rc.compaction_keep_recent_turns);
    let eligible_upper =
        effective_eligible_upper(history, keep, options.protect_tail_from_index, rc);
    if eligible_upper == 0 {
        return Ok(Tier3Result::default());
    }
    let candidates = fold_spans(
        history,
        eligible_upper,
        rc,
        options.compact_seeded_history,
        options.seeds_first_keep_turns,
    );
    let mut groups: Vec<Vec<(usize, usize)>> = vec![candidates.clone()];
    if options.seeds_first_keep_turns.is_some() && !options.compact_seeded_history {
        // While a seeded span is left the run's own spans wait for a later
        // pass; they are tried in this one only when every seeded span failed.
        let seeded_spans: Vec<(usize, usize)> = candidates
            .iter()
            .copied()
            .filter(|span| flag_true(&history[span.0], SESSION_HISTORY_SEED_METADATA_KEY))
            .collect();
        if !seeded_spans.is_empty() {
            let own_spans: Vec<(usize, usize)> = candidates
                .iter()
                .copied()
                .filter(|span| !seeded_spans.contains(span))
                .collect();
            groups = if own_spans.is_empty() {
                vec![seeded_spans]
            } else {
                vec![seeded_spans, own_spans]
            };
        }
    }
    let group_spans: Vec<Vec<(usize, usize)>> = groups
        .iter()
        .map(|group| {
            py_head(group, rc.compaction_fold_max_spans_per_pass)
                .iter()
                .map(|(start, end)| (*start, bounded_span(history, *start, *end, rc)))
                .collect()
        })
        .collect();
    if group_spans.iter().all(|spans| spans.is_empty()) {
        return Ok(Tier3Result::default());
    }
    let mut replacements: BTreeMap<usize, Arc<Message>> = BTreeMap::new();
    let mut drop: HashSet<usize> = HashSet::new();
    let mut result = Tier3Result::default();
    let shared_model = Arc::new(model.clone());
    let shared_store = Arc::new(store.clone());
    let shared_rc = rc.clone();
    let batch_size = rc.compaction_summariser_parallelism;
    let mut attempted = 0i64;
    for spans in &group_spans {
        if result.spans_folded != 0 {
            break;
        }
        if spans.is_empty() {
            continue;
        }
        attempted += spans.len() as i64;
        for offset in batch_starts(spans.len(), batch_size)? {
            let batch = &spans[offset..(offset + batch_size as usize).min(spans.len())];
            let meeting = Rendezvous::new(batch.len());
            let branches: Vec<_> = batch
                .iter()
                .map(|(start, end)| {
                    let members: Vec<Arc<Message>> = history[*start..*end].to_vec();
                    let seed_only = members
                        .iter()
                        .all(|m| flag_true(m, SESSION_HISTORY_SEED_METADATA_KEY));
                    fold_branch(
                        cx.fork(),
                        shared_model.clone(),
                        shared_store.clone(),
                        shared_rc.clone(),
                        members,
                        seed_only,
                        meeting.member(),
                    )
                })
                .collect();
            let outcomes = gather_outcomes(cx, model, branches).await?;
            for ((start, end), outcome) in batch.iter().zip(outcomes) {
                if !outcome.failure.is_empty() {
                    *result.failures.entry(outcome.failure.clone()).or_insert(0) += 1;
                }
                let Some(replacement) = outcome.replacement else {
                    continue;
                };
                if let Some(ledger) = ledger.as_deref_mut() {
                    ledger.absorb(
                        history[*start..*end].iter().map(|m| m.as_ref()),
                        roles,
                        &is_operator_words,
                        &is_compaction_artefact,
                        None,
                        &outcome.pointer,
                    );
                }
                replacements.insert(*start, Arc::new(replacement));
                drop.extend(start + 1..*end);
                state.summarised_turn_ids.insert(outcome.anchor_key.clone());
                result.spans_folded += 1;
                result.messages_folded += (end - start) as i64;
                result.tokens_freed += outcome.tokens_freed;
            }
        }
    }
    result.spans_attempted = attempted;
    if !replacements.is_empty() {
        *history = rebuild(history, &replacements, &drop);
    }
    Ok(result)
}
