// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The floor, the ledger's place and the event payload
//! (`compaction.py:2747-3081` @ 0e80b0c).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::fold::{FOLD_KEY_HEX_CHARS, fold_anchor_key};
use super::summariser::{CompactionStore, LOGGER, store_originals};
use super::units::{
    build_summarisation_units, clip_middle, compaction_reference_indices, first_user_turn_index,
    flag_true, is_compaction_artefact, is_operator_words, seed_protected_indices,
    seeded_answer_indices, seeds_eligible, wrap_compaction_summary,
};
use super::{
    CompactionAttempt, CompactionError, CompactionHistory, FloorResult,
    content_is_already_compacted, effective_eligible_upper, estimate_message_tokens,
    is_compaction_summary,
};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::types::{
    COMPACTION_SUMMARY_METADATA_KEY, ContentBlock, Message, MessageRole,
    SESSION_HISTORY_SEED_METADATA_KEY,
};
use crate::ports::drive::CallCx;
use crate::runtime::context::carrier::carrier_header;
use crate::runtime::context::ledger::{
    LEDGER_METADATA_KEY, Ledger, is_ledger, is_seeded_message, ledger_message,
};
use crate::runtime::result_eviction::tool_names_by_call_id;
use crate::runtime::wire_format::py_strip;

/// On a floor digest: how many messages it stands in for
/// (`COMPACTION_FLOOR_METADATA_KEY`).
pub const COMPACTION_FLOOR_METADATA_KEY: &str = "protocore.compaction_floor";
/// The token cap of the last note a floor digest quotes.
const FLOOR_NOTE_TOKENS: i64 = 120;
/// What every floor digest says after its header.
const FLOOR_EXPLANATION: &str = "These messages were removed without a summary because the context had to shrink and no summary was available. Their exact values, files and operator instructions are in the compaction ledger.";

/// Options of the floor beyond the history.
#[derive(Clone, Debug, Default)]
pub struct FloorOptions {
    /// How many recent user turns the floor keeps; `None` is the constants' value.
    pub keep_recent_turns: Option<i64>,
    /// The index from which no message is dropped.
    pub protect_tail_from_index: Option<i64>,
    /// Whether turns seeded from earlier runs may be dropped too.
    pub compact_seeded_history: bool,
    /// How many of the newest seeded turns a routine pass leaves whole while
    /// it takes the rest first; `None` takes none.
    pub seeds_first_keep_turns: Option<i64>,
    /// The most tokens of the newest seeded answers a routine pass may leave
    /// as they were said; `None` is the share of the window alone.
    pub seeded_answers_budget_tokens: Option<i64>,
}

/// The spans the floor may remove, in removal order (`_floor_units`).
/// The spans the floor may remove, oldest first (`_floor_units`).
pub fn floor_units(
    history: &[Arc<Message>],
    rc: &LoopConstants,
    options: &FloorOptions,
) -> Vec<Vec<usize>> {
    let keep = options
        .keep_recent_turns
        .unwrap_or(rc.compaction_keep_recent_turns);
    let eligible_upper =
        effective_eligible_upper(history, keep, options.protect_tail_from_index, rc);
    if eligible_upper == 0 {
        return Vec::new();
    }
    let mut protected: HashSet<usize> = compaction_reference_indices(history);
    protected.extend(
        history
            .iter()
            .enumerate()
            .filter(|(_, m)| is_ledger(m))
            .map(|(i, _)| i),
    );
    if let Some(first) = first_user_turn_index(history) {
        protected.insert(first);
    }
    protected.extend(seed_protected_indices(
        history,
        options.compact_seeded_history,
        options.seeds_first_keep_turns,
    ));
    let seeds_eligible = seeds_eligible(
        options.compact_seeded_history,
        options.seeds_first_keep_turns,
    );
    if options.seeds_first_keep_turns.is_some() && !options.compact_seeded_history {
        // A routine pass leaves what the newest earlier turns answered as it
        // was said.
        protected.extend(seeded_answer_indices(
            history,
            rc,
            options.seeded_answers_budget_tokens,
            options.seeds_first_keep_turns,
        ));
    }
    let mut units: Vec<Vec<usize>> = build_summarisation_units(history, eligible_upper, &protected)
        .into_iter()
        .map(|u| u.indices)
        .collect();
    for (idx, message) in history.iter().enumerate().take(eligible_upper) {
        if !protected.contains(&idx) && is_compaction_summary(message) {
            units.push(vec![idx]);
        }
    }
    if seeds_eligible {
        units.retain(|unit| {
            let seeded = unit
                .iter()
                .filter(|i| flag_true(&history[**i], SESSION_HISTORY_SEED_METADATA_KEY))
                .count();
            seeded == 0 || seeded == unit.len()
        });
    }
    let seeds_first = options.seeds_first_keep_turns.is_some() && !options.compact_seeded_history;
    units.sort_by_key(|unit| {
        (
            seeds_first && !flag_true(&history[unit[0]], SESSION_HISTORY_SEED_METADATA_KEY),
            is_compaction_summary(&history[unit[0]]),
            unit[0],
        )
    });
    units
}

/// The positions a pass may take out of the window at all
/// (`removable_indices`).
pub fn removable_indices(
    history: &[Arc<Message>],
    rc: &LoopConstants,
    options: &FloorOptions,
) -> HashSet<usize> {
    floor_units(history, rc, options)
        .into_iter()
        .flatten()
        .collect()
}

/// Whether [`run_floor`] has anything it could remove (`floor_has_work`).
pub fn floor_has_work(
    history: &[Arc<Message>],
    rc: &LoopConstants,
    options: &FloorOptions,
) -> bool {
    !floor_units(history, rc, options).is_empty()
}

/// What the floor leaves in place of the spans it removed (`_floor_digest`).
pub fn floor_digest(members: &[Arc<Message>], pointer: &str, rc: &LoopConstants) -> String {
    let mut counts: indexmap::IndexMap<&str, i64> = indexmap::IndexMap::new();
    let mut last_note = "";
    for message in members {
        for block in &message.content_blocks {
            match block {
                ContentBlock::ToolUse(b) => *counts.entry(b.name.as_str()).or_insert(0) += 1,
                ContentBlock::Text(b)
                    if message.role == MessageRole::Assistant && !py_strip(&b.text).is_empty() =>
                {
                    last_note = py_strip(&b.text);
                }
                _ => {}
            }
        }
    }
    let mut lines = vec![
        carrier_header(members.len() as i64, "floor", pointer),
        FLOOR_EXPLANATION.to_string(),
    ];
    if !counts.is_empty() {
        let mut ordered: Vec<(&str, i64)> = counts.into_iter().collect();
        ordered.sort_by_key(|(_, count)| -count);
        lines.push(format!(
            "Tool calls: {}",
            ordered
                .iter()
                .map(|(name, count)| format!("{name} x{count}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !last_note.is_empty() {
        lines.push(format!(
            "Last note in the removed span: {}",
            clip_middle(last_note, FLOOR_NOTE_TOKENS, rc).replace('\n', " ")
        ));
    }
    lines.join("\n")
}

/// Remove the oldest spans, without a model, until `free_target_tokens` are
/// freed (`run_floor`). Rewrites `history` in place.
#[allow(clippy::too_many_arguments)]
pub async fn run_floor(
    cx: &CallCx,
    history: &mut CompactionHistory,
    rc: &LoopConstants,
    free_target_tokens: i64,
    options: &FloorOptions,
    mut ledger: Option<&mut Ledger>,
    roles: &ToolRoleMap,
    store: &CompactionStore,
) -> Result<FloorResult, CompactionError> {
    let units = floor_units(history, rc, options);
    if free_target_tokens <= 0 {
        return Ok(FloorResult::default());
    }
    let mut chosen: Vec<&Vec<usize>> = Vec::new();
    let mut freed = 0i64;
    for unit in &units {
        if freed >= free_target_tokens {
            break;
        }
        chosen.push(unit);
        freed += unit
            .iter()
            .map(|i| estimate_message_tokens(&history[*i], rc))
            .sum::<i64>();
    }
    let reached = freed < free_target_tokens;
    if chosen.is_empty() {
        return Ok(FloorResult {
            reached: true,
            ..FloorResult::default()
        });
    }
    let mut dropped: Vec<usize> = chosen.iter().flat_map(|u| u.iter().copied()).collect();
    dropped.sort_unstable();
    let tool_names: HashMap<String, String> =
        tool_names_by_call_id(history.iter().map(|m| m.as_ref()))
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
    let mut groups: indexmap::IndexMap<bool, Vec<usize>> = indexmap::IndexMap::new();
    for idx in &dropped {
        groups
            .entry(flag_true(&history[*idx], SESSION_HISTORY_SEED_METADATA_KEY))
            .or_default()
            .push(*idx);
    }
    let mut replacements: BTreeMap<usize, Arc<Message>> = BTreeMap::new();
    let mut marker_tokens = 0i64;
    for (seeded, indices) in &groups {
        let members: Vec<Arc<Message>> = indices.iter().map(|i| history[*i].clone()).collect();
        let pointer = store_originals(cx, &members, store, "floor").await?;
        if let Some(ledger) = ledger.as_deref_mut() {
            let names: HashMap<&str, &str> = tool_names
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            ledger.absorb(
                members.iter().map(|m| m.as_ref()),
                roles,
                &is_operator_words,
                &is_compaction_artefact,
                Some(&names),
                &pointer,
            );
        }
        let fold_key = fold_anchor_key(members.iter().map(|m| m.as_ref()));
        let text = wrap_compaction_summary(
            &format!("floor-{}", &fold_key[fold_key.len() - FOLD_KEY_HEX_CHARS..]),
            &floor_digest(&members, &pointer, rc),
            &format!("messages='{}' kind='floor'", members.len()),
        );
        let mut marker = Message::text_message(MessageRole::User, text);
        marker
            .metadata
            .insert(COMPACTION_SUMMARY_METADATA_KEY.into(), Value::Bool(true));
        marker.metadata.insert(
            COMPACTION_FLOOR_METADATA_KEY.into(),
            json!({"messages": members.len()}),
        );
        if *seeded {
            marker
                .metadata
                .insert(SESSION_HISTORY_SEED_METADATA_KEY.into(), Value::Bool(true));
        }
        let marker = Arc::new(marker);
        marker_tokens += estimate_message_tokens(&marker, rc);
        replacements.insert(indices[0], marker);
    }
    let drop: HashSet<usize> = dropped
        .iter()
        .copied()
        .filter(|i| !replacements.contains_key(i))
        .collect();
    *history = super::units::rebuild(history, &replacements, &drop);
    tracing::warn!(
        target: LOGGER,
        "DIAG compaction.floor dropped={} freed={} target={free_target_tokens} reached={}",
        dropped.len(),
        freed - marker_tokens,
        if reached { "True" } else { "False" }
    );
    Ok(FloorResult {
        messages_dropped: dropped.len() as i64,
        tokens_freed: (freed - marker_tokens).max(0),
        reached,
    })
}

/// Where the ledger goes (`_ledger_position`).
pub fn ledger_position(history: &[Arc<Message>], protect_tail_from_index: Option<i64>) -> usize {
    let len = history.len();
    let limit = match protect_tail_from_index {
        None => len,
        Some(index) => (len as i64).min(index).max(0) as usize,
    };
    let mut position = history
        .iter()
        .rposition(|m| is_compaction_summary(m))
        .map(|i| i + 1);
    if position.is_none() {
        position = history
            .iter()
            .rposition(|m| {
                m.role == MessageRole::Tool
                    && m.content_blocks.iter().any(|b| {
                        matches!(b, ContentBlock::ToolResult(r) if content_is_already_compacted(&r.content))
                    })
            })
            .map(|i| i + 1);
    }
    let mut position =
        position.unwrap_or_else(|| first_user_turn_index(history).map_or(0, |i| i + 1));
    position = position.min(limit);
    while position < limit && history[position].role == MessageRole::Tool {
        position += 1;
    }
    if position >= limit && limit < len {
        position = limit;
    }
    while 0 < position && position < len && history[position].role == MessageRole::Tool {
        position -= 1;
    }
    position
}

/// Put the rendered ledger back into `history`; its size in tokens
/// (`place_ledger`).
pub fn place_ledger(
    history: &mut CompactionHistory,
    ledger: &Ledger,
    rc: &LoopConstants,
    protect_tail_from_index: Option<i64>,
) -> i64 {
    let existing: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| is_ledger(m))
        .map(|(i, _)| i)
        .collect();
    let Some(fresh) = ledger_message(ledger, rc) else {
        if !existing.is_empty() {
            history.retain(|m| !is_ledger(m));
        }
        return 0;
    };
    if existing.len() == 1 {
        let at = existing[0];
        let current = history[at].clone();
        let mut without = history.clone();
        without.remove(at);
        let position = ledger_position(&without, protect_tail_from_index);
        if position == at
            && current.text() == fresh.text()
            && is_seeded_message(&current) == is_seeded_message(&fresh)
            && current.metadata.get(LEDGER_METADATA_KEY) == fresh.metadata.get(LEDGER_METADATA_KEY)
        {
            return estimate_message_tokens(&current, rc);
        }
    }
    let mut protect = protect_tail_from_index;
    if !existing.is_empty() {
        history.retain(|m| !is_ledger(m));
        if let Some(index) = protect {
            protect = Some(index - existing.iter().filter(|i| (**i as i64) < index).count() as i64);
        }
    }
    let fresh = Arc::new(fresh);
    let position = ledger_position(history, protect);
    history.insert(position, fresh.clone());
    estimate_message_tokens(&fresh, rc)
}

fn counts(map: &indexmap::IndexMap<String, i64>) -> Value {
    Value::Object(
        map.iter()
            .map(|(k, v)| (k.clone(), Value::from(*v)))
            .collect::<Map<String, Value>>(),
    )
}

/// The `compaction_completed` payload (`compaction_event_payload`).
pub fn compaction_event_payload(attempt: &CompactionAttempt, reason: &str) -> Map<String, Value> {
    let (t1, t2, t3, fl) = (
        attempt.tier1.as_ref(),
        attempt.tier2.as_ref(),
        attempt.tier3.as_ref(),
        attempt.floor.as_ref(),
    );
    let empty = || Value::Object(Map::new());
    let payload = json!({
        "reason": reason,
        "outcome": attempt.outcome,
        "tokens_before": attempt.tokens_before,
        "tokens_after": attempt.tokens_after,
        "prompt_before": attempt.prompt_before,
        "prompt_after": attempt.prompt_after,
        "trigger_threshold": attempt.trigger_tokens,
        "configured_trigger_tokens": attempt.configured_trigger_tokens,
        "trigger_limited_by": attempt.trigger_limited_by,
        "target_tokens": attempt.target_tokens,
        "fixed_tokens": attempt.fixed_tokens,
        "tier1_freed": t1.map_or(0, |t| t.tokens_freed),
        "tier1_masked_by_age": t1.map_or(0, |t| t.masked_by_age),
        "tier2_summarised": t2.map_or(0, |t| t.turns_summarised),
        "tier2_attempted": t2.map_or(0, |t| t.units_attempted),
        "tier2_failures": t2.map_or_else(empty, |t| counts(&t.failures)),
        "tier2_recovered": t2.map_or_else(empty, |t| counts(&t.recovered)),
        "tier3_folded": t3.map_or(0, |t| t.messages_folded),
        "tier3_failures": t3.map_or_else(empty, |t| counts(&t.failures)),
        "floor_dropped": fl.map_or(0, |f| f.messages_dropped),
        "floor_reached": fl.is_some_and(|f| f.reached),
        "ledger_tokens": attempt.ledger_tokens,
        "blob_refs_created": t1.map_or_else(Vec::new, |t| t.blob_refs_created.clone()),
    });
    match payload {
        Value::Object(map) => map,
        _ => unreachable!("an object literal"),
    }
}
