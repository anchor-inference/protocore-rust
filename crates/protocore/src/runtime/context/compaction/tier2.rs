// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tier 2: summarising the oldest spans (`compaction.py:1862-2361` @ 0e80b0c).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use super::summariser::{
    CompactionModel, CompactionStore, Rendezvous, SummaryOutcome, unit_branch,
};
use super::units::{
    SummarisationUnit, build_summarisation_units, compaction_reference_indices,
    compaction_wrapper_floor_tokens, expected_summary_tokens, first_user_turn_index, flag_true,
    is_compaction_artefact, is_operator_words, is_seeded_turn_start, operator_turn_indices,
    rebuild, seed_protected_indices, seeded_answer_indices, session_history_seed_indices, truthy,
};
use super::{
    CompactionError, CompactionHistory, CompactionState, Tier2Result, effective_eligible_upper,
    estimate_message_tokens, is_compaction_summary, stable_turn_key,
};
use crate::contracts::runtime_constants::{LoopConstants, SharedLoopConstants};
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::types::{
    Message, MessageRole, SESSION_HISTORY_SEED_METADATA_KEY, SYNTHETIC_RECOVERY_METADATA_KEY,
};
use crate::exec::cancel::{Native, Settled};
use crate::exec::join::{GatherError, gather_fail_fast};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::runtime::context::ledger::{Ledger, is_ledger};
use crate::runtime::result_eviction::tool_names_by_call_id;

/// Forget the failure counts of units the history no longer holds
/// (`_prune_failed_anchor_keys`).
pub fn prune_failed_anchor_keys(state: &mut CompactionState, history: &[Arc<Message>]) {
    if state.failed_anchor_keys.is_empty() {
        return;
    }
    let present: HashSet<String> = history
        .iter()
        .filter(|m| !is_compaction_summary(m))
        .map(|m| stable_turn_key(m))
        .collect();
    state
        .failed_anchor_keys
        .retain(|key, _| present.contains(key));
}

/// One span a pass would send.
#[derive(Clone, Debug)]
pub struct Tier2Job {
    /// The unit the span summarises.
    pub unit: SummarisationUnit,
    /// The key the summary replaces the unit under.
    pub anchor_key: String,
    /// The span's messages.
    pub messages: Vec<Arc<Message>>,
    /// Their tokens before the summary.
    pub before_tokens: i64,
    /// Whether the span holds only turns seeded from earlier runs.
    pub seed_only: bool,
}

/// What a tier-2 pass would do, before any call (`_Tier2Plan`).
#[non_exhaustive]
pub struct Tier2Plan {
    /// How many synthetic notes the pass drops outright.
    pub synthetic_removed: usize,
    /// The tokens that frees.
    pub synthetic_tokens_freed: i64,
    /// The spans it would send, in order.
    pub jobs: Vec<Tier2Job>,
}

/// Options of tier 2 beyond the history, the model and the state.
#[derive(Clone, Debug, Default)]
pub struct Tier2Options {
    /// How many recent user turns tier 2 leaves alone; `None` is the constants' value.
    pub keep_recent_turns: Option<i64>,
    /// The index from which no message is summarised.
    pub protect_tail_from_index: Option<i64>,
    /// Stop once this many tokens are freed; `None` summarises everything eligible.
    pub free_target_tokens: Option<i64>,
    /// Whether turns seeded from earlier runs may be summarised too.
    pub compact_seeded_history: bool,
    /// How many of the newest seeded turns a routine pass leaves whole while
    /// it takes the rest first; `None` takes none.
    pub seeds_first_keep_turns: Option<i64>,
    /// The most tokens of the newest seeded answers a routine pass may leave
    /// as they were said; `None` is the share of the window alone.
    pub seeded_answers_budget_tokens: Option<i64>,
    /// Whether units whose summary failed before are tried again.
    pub retry_failed_units: bool,
}

/// Decide which units a pass would send (`_plan_tier2`). Removes aged
/// recovery nudges from `history`, the pass's working copy.
pub fn plan_tier2(
    history: &mut CompactionHistory,
    state: &CompactionState,
    rc: &LoopConstants,
    options: &Tier2Options,
) -> Option<Tier2Plan> {
    let keep = options
        .keep_recent_turns
        .unwrap_or(rc.compaction_keep_recent_turns);
    let mut eligible_upper =
        effective_eligible_upper(history, keep, options.protect_tail_from_index, rc);
    if eligible_upper == 0 {
        return None;
    }
    let nudges: HashSet<usize> = (0..eligible_upper)
        .filter(|idx| {
            history[*idx].role == MessageRole::User
                && truthy(history[*idx].metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY))
        })
        .collect();
    let synthetic_tokens_freed: i64 = nudges
        .iter()
        .map(|idx| estimate_message_tokens(&history[*idx], rc))
        .sum();
    if !nudges.is_empty() {
        *history = history
            .iter()
            .enumerate()
            .filter(|(i, _)| !nudges.contains(i))
            .map(|(_, m)| m.clone())
            .collect();
        eligible_upper -= nudges.len();
    }

    let mut protected: HashSet<usize> = HashSet::new();
    if rc.compaction_protect_first_user_turn
        && let Some(first) = first_user_turn_index(history)
    {
        protected.insert(first);
    }
    protected.extend(operator_turn_indices(history));
    protected.extend(seed_protected_indices(
        history,
        options.compact_seeded_history,
        options.seeds_first_keep_turns,
    ));
    let seeds_first = options.seeds_first_keep_turns.is_some() && !options.compact_seeded_history;
    if seeds_first {
        // An earlier turn's question is the operator's wording like any
        // other, and stays whole here, and so do the newest turns' answers.
        protected.extend(
            history
                .iter()
                .enumerate()
                .filter(|(_, m)| is_seeded_turn_start(m))
                .map(|(i, _)| i),
        );
        protected.extend(seeded_answer_indices(
            history,
            rc,
            options.seeded_answers_budget_tokens,
            options.seeds_first_keep_turns,
        ));
    }
    protected.extend(compaction_reference_indices(history));
    protected.extend(
        history
            .iter()
            .enumerate()
            .filter(|(_, m)| is_ledger(m))
            .map(|(i, _)| i),
    );

    let units = build_summarisation_units(history, eligible_upper, &protected);
    let mut candidates: Vec<Tier2Job> = Vec::new();
    for unit in units {
        let anchor = &history[unit.anchor_idx];
        if is_compaction_summary(anchor) {
            continue;
        }
        let anchor_key = stable_turn_key(anchor);
        if state.summarised_turn_ids.contains(&anchor_key) {
            continue;
        }
        if !options.retry_failed_units
            && state
                .failed_anchor_keys
                .get(&anchor_key)
                .copied()
                .unwrap_or(0)
                >= rc.compaction_summary_failed_unit_max_attempts
        {
            continue;
        }
        let messages: Vec<Arc<Message>> =
            unit.indices.iter().map(|i| history[*i].clone()).collect();
        let seeded = messages
            .iter()
            .filter(|m| flag_true(m, SESSION_HISTORY_SEED_METADATA_KEY))
            .count();
        if seeded > 0 && seeded < messages.len() {
            continue;
        }
        let seed_only = seeded == messages.len();
        let before_tokens = messages
            .iter()
            .map(|m| estimate_message_tokens(m, rc))
            .sum();
        candidates.push(Tier2Job {
            unit,
            anchor_key,
            messages,
            before_tokens,
            seed_only,
        });
    }
    let mut jobs = group_small_units(history, candidates, rc);
    if seeds_first {
        let (seeded, own): (Vec<Tier2Job>, Vec<Tier2Job>) =
            jobs.into_iter().partition(|job| job.seed_only);
        jobs = seeded.into_iter().chain(own).collect();
    }
    Some(Tier2Plan {
        synthetic_removed: nudges.len(),
        synthetic_tokens_freed,
        jobs,
    })
}

/// Adjacent units joined into spans of up to
/// `compaction_summary_group_max_tokens` (`_group_small_units`).
pub fn group_small_units(
    history: &[Arc<Message>],
    candidates: Vec<Tier2Job>,
    rc: &LoopConstants,
) -> Vec<Tier2Job> {
    let cap = rc.compaction_summary_group_max_tokens;
    let mut jobs: Vec<Tier2Job> = Vec::new();
    let mut group: Vec<Tier2Job> = Vec::new();
    let flush = |group: &mut Vec<Tier2Job>, jobs: &mut Vec<Tier2Job>| {
        if let Some(first) = group.first() {
            let tokens: i64 = group.iter().map(|m| m.before_tokens).sum();
            let floor = compaction_wrapper_floor_tokens(&first.anchor_key, rc)
                .max(rc.compaction_summary_min_unit_tokens);
            if tokens > floor {
                let indices: Vec<usize> = group
                    .iter()
                    .flat_map(|m| m.unit.indices.iter().copied())
                    .collect();
                jobs.push(Tier2Job {
                    unit: SummarisationUnit {
                        anchor_idx: first.unit.anchor_idx,
                        indices: indices.clone(),
                    },
                    anchor_key: first.anchor_key.clone(),
                    messages: indices.iter().map(|i| history[*i].clone()).collect(),
                    before_tokens: tokens,
                    seed_only: first.seed_only,
                });
            }
        }
        group.clear();
    };
    let contiguous = |unit: &SummarisationUnit| {
        let first = unit.indices[0];
        unit.indices
            .iter()
            .enumerate()
            .all(|(offset, index)| *index == first + offset)
    };
    for candidate in candidates {
        if cap <= 0 || candidate.before_tokens >= cap || !contiguous(&candidate.unit) {
            flush(&mut group, &mut jobs);
            group.push(candidate);
            flush(&mut group, &mut jobs);
            continue;
        }
        if let (Some(first), Some(last)) = (group.first(), group.last()) {
            let held: i64 = group.iter().map(|m| m.before_tokens).sum();
            if candidate.unit.indices[0] != last.unit.indices[last.unit.indices.len() - 1] + 1
                || candidate.seed_only != first.seed_only
                || held + candidate.before_tokens > cap
            {
                flush(&mut group, &mut jobs);
            }
        }
        group.push(candidate);
    }
    flush(&mut group, &mut jobs);
    jobs
}

/// Whether [`run_tier2_summarisation`] would send or drop anything
/// (`tier2_has_work`).
pub fn tier2_has_work(
    history: &[Arc<Message>],
    state: &CompactionState,
    rc: &LoopConstants,
    options: &Tier2Options,
) -> bool {
    if history.is_empty() {
        return false;
    }
    let mut copy = history.to_vec();
    plan_tier2(&mut copy, state, rc, options)
        .is_some_and(|plan| plan.synthetic_removed > 0 || !plan.jobs.is_empty())
}

/// `range(0, n, step)` as Python takes it: a zero step raises.
pub(crate) fn batch_starts(len: usize, step: i64) -> Result<Vec<usize>, CompactionError> {
    if step == 0 {
        return Err(CompactionError::Value(
            "range() arg 3 must not be zero".to_string(),
        ));
    }
    if step < 0 {
        return Ok(Vec::new());
    }
    Ok((0..len).step_by(step as usize).collect())
}

/// The outcomes of one batch of summariser calls (`await asyncio.gather(...)`):
/// the first call to raise ends the batch with its error, the others are
/// left to finish on their own.
pub(crate) async fn gather_outcomes<F>(
    cx: &CallCx,
    model: &CompactionModel,
    branches: Vec<F>,
) -> Result<Vec<SummaryOutcome>, CompactionError>
where
    F: std::future::Future<Output = Result<SummaryOutcome, PortError>> + Send + 'static,
{
    let branches: Vec<Native<F>> = branches.into_iter().map(Native::new).collect();
    match gather_fail_fast(cx.cancel(), model.detach.as_ref(), branches).await {
        Ok(outputs) => outputs
            .into_iter()
            .map(|o| match o {
                Settled::Done(result) => result.map_err(CompactionError::from),
                Settled::Cancelled => Err(CompactionError::Port(PortError::cancelled())),
            })
            .collect(),
        Err(GatherError::Failed {
            output: Settled::Done(Err(error)),
            ..
        }) => Err(CompactionError::Port(error)),
        Err(_) => Err(CompactionError::Port(PortError::cancelled())),
    }
}

fn count(map: &mut indexmap::IndexMap<String, i64>, key: &str) {
    *map.entry(key.to_string()).or_insert(0) += 1;
}

/// Summarise old turns via the compaction model
/// (`run_tier2_summarisation`). Rewrites `history` in place.
#[allow(clippy::too_many_arguments)]
pub async fn run_tier2_summarisation(
    cx: &CallCx,
    history: &mut CompactionHistory,
    model: &CompactionModel,
    state: &mut CompactionState,
    rc: &SharedLoopConstants,
    options: &Tier2Options,
    store: &CompactionStore,
    mut ledger: Option<&mut Ledger>,
    roles: &ToolRoleMap,
) -> Result<Tier2Result, CompactionError> {
    if history.is_empty() {
        state.failed_anchor_keys.clear();
        return Ok(Tier2Result::default());
    }
    let mut working = history.clone();
    let mut summarised_turn_ids = state.summarised_turn_ids.clone();
    let mut failed_anchor_keys = state.failed_anchor_keys.clone();
    let Some(plan) = plan_tier2(&mut working, state, rc, options) else {
        prune_failed_anchor_keys(state, &working);
        return Ok(Tier2Result::default());
    };
    let jobs = plan.jobs;
    let mut summarised = 0i64;
    let mut freed = plan.synthetic_tokens_freed;
    let mut replacements: BTreeMap<usize, Arc<Message>> = BTreeMap::new();
    let mut drop: HashSet<usize> = HashSet::new();
    let mut result = Tier2Result::default();
    let tool_names: Arc<HashMap<String, String>> = Arc::new(
        tool_names_by_call_id(working.iter().map(|m| m.as_ref()))
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    );
    let shared_model = Arc::new(model.clone());
    let shared_store = Arc::new(store.clone());
    let shared_rc = rc.clone();
    let mut attempted = 0i64;
    let batch_size = rc.compaction_summariser_parallelism;
    // In a routine pass that works through seeded spans first, no batch holds
    // both a seed-only job and one of the run's own, and a batch holds no
    // more jobs than what is still owed needs, each counted at what its
    // summary is expected to free.
    let seeds_first = options.seeds_first_keep_turns.is_some() && !options.compact_seeded_history;
    let sized_for = if seeds_first && !session_history_seed_indices(&working).is_empty() {
        options.free_target_tokens
    } else {
        None
    };
    let job_groups: Vec<Vec<&Tier2Job>> = if seeds_first {
        vec![
            jobs.iter().filter(|job| job.seed_only).collect(),
            jobs.iter().filter(|job| !job.seed_only).collect(),
        ]
    } else {
        vec![jobs.iter().collect()]
    };
    if job_groups.iter().any(|group| !group.is_empty()) {
        // `range(0, n, 0)` of the pin's loop; the constants never allow it.
        batch_starts(1, batch_size)?;
    }
    // A negative size sends nothing, as the pin's `range` of it did.
    let batch_size = usize::try_from(batch_size).unwrap_or(0);
    let mut cursors: Vec<usize> = vec![0; job_groups.len()];
    'batches: for (group_at, group) in job_groups.iter().enumerate() {
        while batch_size > 0 && cursors[group_at] < group.len() {
            let offset = cursors[group_at];
            let mut size = batch_size;
            if let Some(target) = sized_for {
                let owed = target - freed;
                size = 0;
                let mut covered = 0i64;
                for job in &group[offset..(offset + batch_size).min(group.len())] {
                    size += 1;
                    covered += (job.before_tokens
                        - expected_summary_tokens(&job.anchor_key, job.before_tokens, rc))
                    .max(0);
                    if covered >= owed {
                        break;
                    }
                }
            }
            cursors[group_at] += size;
            let batch = &group[offset..(offset + size).min(group.len())];
            if let Some(target) = options.free_target_tokens
                && freed >= target
            {
                break 'batches;
            }
            attempted += batch.len() as i64;
            // The calls of a batch go out together, whatever each unit's reads cost.
            let meeting = Rendezvous::new(batch.len());
            let branches: Vec<_> = batch
                .iter()
                .map(|job| {
                    unit_branch(
                        cx.fork(),
                        shared_model.clone(),
                        shared_store.clone(),
                        shared_rc.clone(),
                        tool_names.clone(),
                        job.messages.clone(),
                        job.anchor_key.clone(),
                        format!("tier2 unit anchor_idx={}", job.unit.anchor_idx),
                        job.before_tokens,
                        meeting.member(),
                    )
                })
                .collect();
            let outcomes = gather_outcomes(cx, model, branches).await?;
            for (job, outcome) in batch.iter().zip(outcomes) {
                if !outcome.failure.is_empty() {
                    count(&mut result.failures, &outcome.failure);
                }
                if !outcome.recovered.is_empty() {
                    count(&mut result.recovered, &outcome.recovered);
                }
                let Some(mut replacement) = outcome.replacement else {
                    if outcome.repeatable_failure {
                        *failed_anchor_keys
                            .entry(outcome.anchor_key.clone())
                            .or_insert(0) += 1;
                    }
                    continue;
                };
                if job.seed_only {
                    replacement
                        .metadata
                        .insert(SESSION_HISTORY_SEED_METADATA_KEY.into(), Value::Bool(true));
                }
                replacements.insert(job.unit.anchor_idx, Arc::new(replacement));
                if let Some(ledger) = ledger.as_deref_mut() {
                    let names: HashMap<&str, &str> = tool_names
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    ledger.absorb(
                        job.messages.iter().map(|m| m.as_ref()),
                        roles,
                        &is_operator_words,
                        &is_compaction_artefact,
                        Some(&names),
                        &outcome.pointer,
                    );
                }
                drop.extend(
                    job.unit
                        .indices
                        .iter()
                        .copied()
                        .filter(|i| *i != job.unit.anchor_idx),
                );
                summarised_turn_ids.insert(outcome.anchor_key.clone());
                summarised += 1;
                freed += outcome.tokens_freed;
            }
        }
    }
    if !replacements.is_empty() || !drop.is_empty() {
        working = rebuild(&working, &replacements, &drop);
    }
    *history = working;
    state.summarised_turn_ids = summarised_turn_ids;
    state.failed_anchor_keys = failed_anchor_keys;
    prune_failed_anchor_keys(state, history);
    result.turns_summarised = summarised;
    result.tokens_freed = freed;
    result.units_attempted = attempted;
    Ok(result)
}
