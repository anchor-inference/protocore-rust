// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ 5e0f073: what a turn
//! must not inherit — `_reset_per_turn_state` (`:1904-1970`) and the
//! forcing a continuation carries across it (`run`, `:2048-2071`).
//!
//! `rearm()` (`:2595`) rebuilds every attribute not in
//! `_REARM_PRESERVED_ATTRS`; the skeleton's share of it is
//! [`rearm_state`], and each module that keeps state in an
//! [`crate::ports::engine_view::EngineSlots`] slot is cleared with the slots.

use super::state::EngineState;

/// The counters and latches `_reset_per_turn_state` puts back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PerTurnState {
    /// `_tool_call_truncated_recovery_count`.
    pub tool_call_truncated_recovery_count: i64,
    /// `_post_tool_empty_nudge_count`.
    pub post_tool_empty_nudge_count: i64,
    /// `_empty_completion_redrive_count`.
    pub empty_completion_redrive_count: i64,
    /// `_terminal_call_forced`.
    pub terminal_call_forced: bool,
    /// `_terminal_call_forced_attempts`.
    pub terminal_call_forced_attempts: i64,
    /// `_terminal_call_forced_mode`.
    pub terminal_call_forced_mode: Option<String>,
    /// `_transient_stream_retry_count`.
    pub transient_stream_retry_count: i64,
}

/// The forcing a continuation run carries (`carried_forcing`, `:2048-2058`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CarriedForcing {
    /// Whether a tool was being forced.
    pub forced: bool,
    /// How many forced attempts were made.
    pub attempts: i64,
    /// The forcing mode, when one was set.
    pub mode: Option<String>,
}

/// `_reset_per_turn_state()` (`query_engine.py:1904`). Idempotent.
pub fn reset_per_turn_state(state: &mut EngineState) {
    state.per_turn.tool_call_truncated_recovery_count = 0;
    state.per_turn.post_tool_empty_nudge_count = 0;
    state.per_turn.empty_completion_redrive_count = 0;
    state.terminal_only_active = false;
    state.per_turn.terminal_call_forced = false;
    state.per_turn.terminal_call_forced_attempts = 0;
    state.per_turn.terminal_call_forced_mode = None;
    state.per_turn.transient_stream_retry_count = 0;
}

/// The forcing of the turn being continued (`initial_message is None`).
pub fn take_forcing(state: &EngineState) -> CarriedForcing {
    CarriedForcing {
        forced: state.per_turn.terminal_call_forced,
        attempts: state.per_turn.terminal_call_forced_attempts,
        mode: state.per_turn.terminal_call_forced_mode.clone(),
    }
}

/// Put a carried forcing back after the reset (`:2059-2071`): the latch
/// that goes with a forcing goes with it.
pub fn restore_forcing(state: &mut EngineState, carried: CarriedForcing) {
    state.per_turn.terminal_call_forced = carried.forced;
    state.per_turn.terminal_call_forced_attempts = carried.attempts;
    state.per_turn.terminal_call_forced_mode = carried.mode;
    if state.per_turn.terminal_call_forced {
        state.terminal_only_active = true;
    }
}

/// `QueryEngine._REARM_PRESERVED_ATTRS` of the reference
/// (`query_engine.py:945`): the attributes a re-arm keeps, by their
/// reference names.
pub const REARM_PRESERVED_ATTRS: &[&str] = &[
    "_catalogue_takes_loaded_rules",
    "_dispatched_history",
    "_exact_token_counts",
    "_follow_up_queue",
    "_last_request_manifest",
    "_last_step_settings",
    "_live_model_name",
    "_live_reasoning_effort",
    "_live_thinking_enabled",
    "_pending_seed_tool_groups",
    "_persisted_history",
    "_persisted_history_epoch",
    "_pinned_tool_result_ids",
    "_prompt_anchor",
    "_queue_sync",
    "_request_overhead_tokens_raw",
    "_restored_deferred_groups",
    "_restored_model_change",
    "_resumed_background_task_ids",
    "_resumed_skill_catalog_sha256",
    "_seeded_tool_names",
    "_skill_catalog_block",
    "_steer_queue",
    "_token_estimate_calibration_baseline",
    "_token_estimate_calibration_model",
    "_tool_call_ids_used",
    "_tool_deferral",
    "_tool_deferral_key",
    "_tool_group_rules_given",
    "_tool_rules_mark",
    "_tool_shared_state_lock",
    "_trimmed_tool_result_ids",
    "active_rule_paths",
    "background_pool",
    "blobs",
    "compact_checkpoint",
    "compaction_llm",
    "compaction_state",
    "config",
    "context_manager",
    "discovered_rules",
    "events",
    "history",
    "hooks",
    "lanes",
    "last_heartbeat_ms",
    "last_observed_prompt_tokens",
    "lifecycle_hooks",
    "llm",
    "open_intents",
    "profile_audit",
    "provider_chain",
    "run_state",
    "session_grants",
    "skills",
    "spans",
    "tool_outcome_store",
    "tool_safety_policies",
    "tools",
    "turn_policies",
    "usage_rows",
];

/// The skeleton's share of `rearm()` (`:2595-2696`): every field of
/// [`EngineState`] goes back to its constructor value - `state` included
/// (PENDING), the turn count, the usage, the run clock - except those
/// `_REARM_PRESERVED_ATTRS` (`:940-1090`) names. The state is taken apart
/// field by field, each one kept or dropped by name: a field added to
/// [`EngineState`] does not compile here until its lifetime is decided, as
/// the pin's inventory test (`test_rearm_state_inventory.py`) refuses an
/// attribute neither list classifies. Then `compaction_state.reset_retries()`
/// (`:2688`). The caller checks `is_terminal` first, and clears the slots,
/// the stop flag and the run state's streaks.
pub fn rearm_state(state: &mut EngineState) {
    let EngineState {
        // Kept: `_REARM_PRESERVED_ATTRS`.
        history,
        persisted_history,
        persisted_history_epoch,
        // The ids the conversation has used: the history carries on into the
        // next turn and so do they.
        tool_call_ids_used,
        compaction_state,
        compact_checkpoint,
        last_observed_prompt_tokens,
        prompt_anchor,
        dispatched_history,
        token_estimate_calibration_baseline,
        token_estimate_calibration_model,
        request_overhead_tokens_raw,
        skill_catalog_block,
        // `_tool_deferral` and the seven names beside it.
        deferral,
        open_intents,
        restored_model_change,
        live_model_name,
        last_step_settings,
        // `_steer_queue`, `_follow_up_queue`, `_queue_sync`.
        live_queues,
        resumed_skill_catalog_sha256,
        resumed_background_task_ids,
        // The records the caller owns and reads back.
        active_rule_paths,
        discovered_rules,
        session_grants,
        profile_audit,
        usage_rows,
        lanes,
        spans,
        // The host's liveness stamp (`_REARM_PRESERVED_ATTRS`).
        last_heartbeat_ms,
        exact_token_counts,
        live_reasoning_effort,
        live_thinking_enabled,
        last_request_manifest,
        pinned_tool_result_ids,
        trimmed_tool_result_ids,
        // Kept: the memo of the history's estimate, derived from the
        // history alone (no attribute of the pin).
        history_estimate,
        // Reset: the state machine and the run's own totals.
        state: _,
        turn_count: _,
        total_usage: _,
        run_started_monotonic: _,
        run_started_epoch: _,
        run_settled_emitted: _,
        tool_call_ledger: _,
        tool_call_ledger_seq: _,
        tool_call_ledger_truncated: _,
        run_cause: _,
        terminal_only_active: _,
        // Reset: per-turn wire bookkeeping.
        block_idx: _,
        wire_round_seq: _,
        last_dispatched_prompt: _,
        exact_count_model: _,
        pending_interrupts: _,
        // Reset: recovery budgets and proactive compaction's memory.
        compaction_backoff_left: _,
        compaction_backoff_prompt_tokens: _,
        proactive_suspension_gates_left: _,
        proactive_suspension_prompt_tokens: _,
        idle_compaction_probe: _,
        compaction_attempted_for_current_turn: _,
        reactive_compaction_attempted_for_current_turn: _,
        proactive_compaction_attempted_for_next_message: _,
        last_fitted_request_max_tokens: _,
        context_overflow_retry_max_tokens: _,
        context_overflow_corrective_retry_count: _,
        max_output_recovery_count: _,
        terminal_backstop_turn_active: _,
        per_turn: _,
        provider_chain_advances: _,
        consecutive_empty_responses: _,
        reasoning_length_cut_count: _,
        stored_stream_error: _,
        classified_reasoning_effort: _,
        reasoning_effort_classified: _,
        // Reset: the verification lifecycle of the run.
        verification_lifecycle: _,
        // Reset: the death-spiral flag and the answer-quality latches.
        skip_terminal_hooks: _,
        finalize_prose_gate_used: _,
        pointer_answer_repair_attempts: _,
        pointer_answer_repair_released: _,
        run_delegated: _,
        // Reset: the loop guard and the circuit breaker.
        identical_tool_counts: _,
        loop_guard_nudge_count: _,
        circuit_broken_tools: _,
        circuit_breaker_trip_caps: _,
        // Reset: the refused-call tally of the wind-down, which starts over
        // with the turn.
        refused_tool_call_ids: _,
        refused_calls_unreported: _,
        // Reset: large-file convergence of the current turn.
        turns_since_last_byte_adding_mutation: _,
        longfile_turn_added_bytes: _,
    } = std::mem::take(state);
    let mut fresh = EngineState {
        history,
        persisted_history,
        persisted_history_epoch,
        tool_call_ids_used,
        compaction_state,
        compact_checkpoint,
        last_observed_prompt_tokens,
        prompt_anchor,
        dispatched_history,
        token_estimate_calibration_baseline,
        token_estimate_calibration_model,
        request_overhead_tokens_raw,
        skill_catalog_block,
        deferral,
        open_intents,
        restored_model_change,
        live_model_name,
        last_step_settings,
        live_queues,
        resumed_skill_catalog_sha256,
        resumed_background_task_ids,
        // The records the caller owns and reads back.
        active_rule_paths,
        discovered_rules,
        session_grants,
        profile_audit,
        usage_rows,
        lanes,
        spans,
        last_heartbeat_ms,
        exact_token_counts,
        live_reasoning_effort,
        live_thinking_enabled,
        last_request_manifest,
        pinned_tool_result_ids,
        trimmed_tool_result_ids,
        history_estimate,
        ..EngineState::default()
    };
    fresh.compaction_state.reset_retries();
    *state = fresh;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_continuation_keeps_its_forcing_and_its_latch() {
        let mut s = EngineState::default();
        s.per_turn.terminal_call_forced = true;
        s.per_turn.terminal_call_forced_attempts = 2;
        s.per_turn.transient_stream_retry_count = 3;
        let carried = take_forcing(&s);
        reset_per_turn_state(&mut s);
        assert_eq!(s.per_turn, PerTurnState::default());
        assert!(!s.terminal_only_active);
        restore_forcing(&mut s, carried);
        assert!(s.per_turn.terminal_call_forced);
        assert_eq!(s.per_turn.terminal_call_forced_attempts, 2);
        assert!(s.terminal_only_active);
        assert_eq!(s.per_turn.transient_stream_retry_count, 0);
    }

    #[test]
    fn rearm_keeps_exactly_the_preserved_attributes() {
        let mut s = EngineState {
            turn_count: 3,
            deferral: crate::runtime::tool_deferral::DeferralState {
                tool_rules_mark: "mark".into(),
                ..Default::default()
            },
            skill_catalog_block: Some(String::new()),
            last_observed_prompt_tokens: 9,
            request_overhead_tokens_raw: 4,
            token_estimate_calibration_model: "m".into(),
            token_estimate_calibration_baseline: 1.5,
            turns_since_last_byte_adding_mutation: 2,
            live_model_name: Some("live".into()),
            ..EngineState::default()
        };
        s.compaction_state.retry_count = 2;
        s.compaction_state.blob_refs_created.push("b".into());
        rearm_state(&mut s);
        assert_eq!(s.turn_count, 0);
        assert_eq!(s.turns_since_last_byte_adding_mutation, 0);
        assert_eq!(s.deferral.tool_rules_mark, "mark");
        assert_eq!(s.skill_catalog_block.as_deref(), Some(""));
        assert_eq!(s.last_observed_prompt_tokens, 9);
        assert_eq!(s.request_overhead_tokens_raw, 4);
        assert_eq!(s.token_estimate_calibration_model, "m");
        assert_eq!(s.token_estimate_calibration_baseline, 1.5);
        assert_eq!(s.live_model_name.as_deref(), Some("live"));
        assert_eq!(s.compaction_state.retry_count, 0);
        assert_eq!(s.compaction_state.blob_refs_created, vec!["b".to_string()]);
    }
}
