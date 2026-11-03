// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every attribute of the native engine has a lifetime across a re-arm.
//!
//! The reference's inventory test reads the engine's constructor source and
//! the package's text to find every attribute, then requires each to be
//! either continuity a re-armed engine keeps (`_REARM_PRESERVED_ATTRS`) or
//! a per-run allowance it starts over, and every attribute attached outside
//! the constructor to be dropped. The native engine declares its attributes
//! as types, so the same property is asked of them:
//!
//! * a re-arm keeps the preserved fields and puts the run's counters, clocks
//!   and latches back to their constructor values (the fields the turn
//!   writes so far; the full inventory, checked field by field, comes with
//!   the declaration of the whole engine state);
//! * what other modules attach to the engine (its `EngineSlots`) is dropped
//!   by a re-arm, with the stop flag.

#[path = "integration/harness.rs"]
mod harness;

use std::sync::Arc;

use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::EngineState;
use protocore::runtime::query_engine::rearm::{PerTurnState, rearm_state};
use protocore::runtime::usage::TokenUsage;

/// A spent state: the turn's counters, clocks and latches moved, a model
/// rung and a restore left to announce, one message of history.
fn spent() -> EngineState {
    let mut history = HistorySnapshot::new();
    history.push(Arc::new(Message::text_message(MessageRole::User, "hi")));
    let mut state = EngineState {
        history,
        state: LoopState::Completed,
        turn_count: 3,
        block_idx: 4,
        wire_round_seq: 2,
        run_started_monotonic: 1.5,
        run_started_epoch: 2.5,
        total_usage: TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            ..TokenUsage::default()
        },
        live_model_name: Some("rung-2".into()),
        restored_model_change: Some(("a".into(), "b".into())),
        compaction_backoff_left: 1,
        compaction_backoff_prompt_tokens: 100,
        terminal_only_active: true,
        turns_since_last_byte_adding_mutation: 2,
        longfile_turn_added_bytes: true,
        last_observed_prompt_tokens: 77,
        request_overhead_tokens_raw: 9,
        consecutive_empty_responses: 2,
        reasoning_length_cut_count: 1,
        skip_terminal_hooks: true,
        proactive_suspension_gates_left: 3,
        ..EngineState::default()
    };
    state.per_turn = PerTurnState {
        tool_call_truncated_recovery_count: 1,
        post_tool_empty_nudge_count: 1,
        empty_completion_redrive_count: 1,
        terminal_call_forced: true,
        terminal_call_forced_attempts: 2,
        terminal_call_forced_mode: Some("required".into()),
        transient_stream_retry_count: 1,
    };
    state
}

#[test]
fn a_rearm_keeps_the_continuity_and_starts_the_run_over() {
    let before = spent();
    let fresh = EngineState::default();
    let mut after = before.clone();
    rearm_state(&mut after);
    // Preserved: the continuity the next turn needs.
    assert_eq!(after.history.len(), before.history.len());
    assert_eq!(after.live_model_name, before.live_model_name);
    assert_eq!(after.restored_model_change, before.restored_model_change);
    assert_eq!(
        after.last_observed_prompt_tokens,
        before.last_observed_prompt_tokens
    );
    assert_eq!(
        after.request_overhead_tokens_raw,
        before.request_overhead_tokens_raw
    );
    // Started over: the run's allowances, counters, clocks and latches.
    assert_eq!(after.state, fresh.state);
    assert_eq!(after.turn_count, fresh.turn_count);
    assert_eq!(after.block_idx, fresh.block_idx);
    assert_eq!(after.wire_round_seq, fresh.wire_round_seq);
    assert_eq!(after.run_started_monotonic, fresh.run_started_monotonic);
    assert_eq!(after.run_started_epoch, fresh.run_started_epoch);
    assert_eq!(after.total_usage, fresh.total_usage);
    assert_eq!(after.compaction_backoff_left, fresh.compaction_backoff_left);
    assert_eq!(
        after.compaction_backoff_prompt_tokens,
        fresh.compaction_backoff_prompt_tokens
    );
    assert_eq!(after.per_turn, fresh.per_turn);
    assert_eq!(after.terminal_only_active, fresh.terminal_only_active);
    assert_eq!(
        after.turns_since_last_byte_adding_mutation,
        fresh.turns_since_last_byte_adding_mutation
    );
    assert_eq!(
        after.longfile_turn_added_bytes,
        fresh.longfile_turn_added_bytes
    );
    assert_eq!(
        after.consecutive_empty_responses,
        fresh.consecutive_empty_responses
    );
    assert_eq!(
        after.reasoning_length_cut_count,
        fresh.reasoning_length_cut_count
    );
    assert_eq!(after.skip_terminal_hooks, fresh.skip_terminal_hooks);
    assert_eq!(
        after.proactive_suspension_gates_left,
        fresh.proactive_suspension_gates_left
    );
}

#[derive(Default)]
struct Attached {
    cached: Option<String>,
}

#[test]
fn what_other_modules_attach_is_dropped_by_a_rearm() {
    let rig = harness::rig();
    let engine = &rig.engine;
    engine
        .slots()
        .with_unwitnessed::<Attached, _>(|a| a.cached = Some("loop cache".into()));
    engine.with_state_host(|s| *s = spent());
    engine.stop_flag().set();
    engine.rearm().expect("a terminal engine re-arms");
    assert_eq!(
        engine
            .slots()
            .with_unwitnessed::<Attached, _>(|a| a.cached.clone()),
        None
    );
    assert!(!engine.stop_requested());
    assert_eq!(engine.state(), LoopState::Pending);
    assert_eq!(engine.history().len(), 1);
}
