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
//! * the engine's state is destructured field by field below, so a new field
//!   does not compile until it is classified here;
//! * a re-arm keeps exactly the preserved fields and puts every other field
//!   back to its constructor value;
//! * what other modules attach to the engine (its `EngineSlots`) is dropped
//!   by a re-arm, with the stop flag.

#[path = "integration/harness.rs"]
mod harness;

use std::sync::Arc;

use protocore::contracts::interrupt::PendingInterrupt;
use protocore::contracts::types::{Message, MessageRole};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::EngineState;
use protocore::runtime::query_engine::rearm::{PerTurnState, rearm_state};
use protocore::runtime::usage::TokenUsage;

/// A state whose every field differs from the constructor's value.
fn spent() -> EngineState {
    let mut history = HistorySnapshot::new();
    history.push(Arc::new(Message::text_message(MessageRole::User, "hi")));
    EngineState {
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
        pending_interrupts: Vec::<PendingInterrupt>::new(),
        compaction_backoff_left: 1,
        compaction_backoff_prompt_tokens: 100,
        per_turn: PerTurnState {
            tool_call_truncated_recovery_count: 1,
            post_tool_empty_nudge_count: 1,
            empty_completion_redrive_count: 1,
            terminal_call_forced: true,
            terminal_call_forced_attempts: 2,
            terminal_call_forced_mode: Some("required".into()),
            transient_stream_retry_count: 1,
        },
        terminal_only_active: true,
    }
}

#[test]
fn every_state_field_is_kept_or_started_over_by_a_rearm() {
    let before = spent();
    let fresh = EngineState::default();
    let mut after = before.clone();
    rearm_state(&mut after);
    // Exhaustive: a field added to the state without a lifetime here does
    // not compile.
    let EngineState {
        history,
        state,
        turn_count,
        block_idx,
        wire_round_seq,
        run_started_monotonic,
        run_started_epoch,
        total_usage,
        live_model_name,
        restored_model_change,
        pending_interrupts,
        compaction_backoff_left,
        compaction_backoff_prompt_tokens,
        per_turn,
        terminal_only_active,
    } = after;
    // Preserved: the continuity the next turn needs.
    assert_eq!(history.len(), before.history.len());
    assert_eq!(live_model_name, before.live_model_name);
    assert_eq!(restored_model_change, before.restored_model_change);
    // Started over: everything else is the constructor's value.
    assert_eq!(state, fresh.state);
    assert_eq!(turn_count, fresh.turn_count);
    assert_eq!(block_idx, fresh.block_idx);
    assert_eq!(wire_round_seq, fresh.wire_round_seq);
    assert_eq!(run_started_monotonic, fresh.run_started_monotonic);
    assert_eq!(run_started_epoch, fresh.run_started_epoch);
    assert_eq!(total_usage, fresh.total_usage);
    assert_eq!(pending_interrupts, fresh.pending_interrupts);
    assert_eq!(compaction_backoff_left, fresh.compaction_backoff_left);
    assert_eq!(
        compaction_backoff_prompt_tokens,
        fresh.compaction_backoff_prompt_tokens
    );
    assert_eq!(per_turn, fresh.per_turn);
    assert_eq!(terminal_only_active, fresh.terminal_only_active);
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
