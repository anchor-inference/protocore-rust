// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The reasoning controls a reasoning-only length cut overrides
//! (`_step_reasoning_after_cut`, `query.py:405`): the step ladder, the
//! effective controls reading the override first, the snapshot carrying it,
//! a resume putting it back, and a terminal state, a re-arm and the restore
//! clearing it (`query_engine.py:4331-4356`, `:2710`, `:4142-4151`).

#[path = "integration/harness.rs"]
pub mod harness;

use harness::rig;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query::recovery::{
    ReasoningRecovery, clear_reasoning_recovery_overrides, reasoning_recovery, step_reasoning,
};
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use serde_json::{Map, Value, json};

fn engine(run_mode: &str) -> QueryEngine {
    let base = rig().engine;
    let mut config = (*base.config()).clone();
    config.thinking_enabled = true;
    config.reasoning_effort = "high".into();
    config.run_mode = run_mode.into();
    QueryEngine::new(config, (*base.ports()).clone()).unwrap()
}

fn snapshot_of(engine: &QueryEngine) -> Map<String, Value> {
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    snapshot_with(&cx, engine).unwrap()
}

#[test]
fn the_ladder_lowers_the_effort_then_turns_thinking_off_then_stops() {
    let e = engine("direct");
    assert_eq!(
        step_reasoning(&e, 1).as_deref(),
        Some("reasoning_effort=low")
    );
    assert_eq!(e.effective_reasoning_effort(), "low");
    assert!(e.effective_thinking_enabled());
    assert_eq!(step_reasoning(&e, 2).as_deref(), Some("thinking=off"));
    assert!(!e.effective_thinking_enabled());
    assert_eq!(step_reasoning(&e, 3), None);
    clear_reasoning_recovery_overrides(&e);
    assert_eq!(e.effective_reasoning_effort(), "high");
    assert!(e.effective_thinking_enabled());
}

#[test]
fn a_first_round_already_at_low_effort_goes_straight_to_thinking() {
    let e = engine("direct");
    let mut config = (*e.config()).clone();
    config.reasoning_effort = "low".into();
    e.set_config(config);
    assert_eq!(step_reasoning(&e, 1).as_deref(), Some("thinking=off"));
}

#[test]
fn deep_mode_never_turns_thinking_off() {
    let e = engine("deep");
    assert_eq!(
        step_reasoning(&e, 1).as_deref(),
        Some("reasoning_effort=low")
    );
    assert_eq!(step_reasoning(&e, 2), None);
    assert!(e.effective_thinking_enabled());
}

#[test]
fn a_terminal_state_resets_the_overrides_and_the_cut_count() {
    let e = engine("direct");
    step_reasoning(&e, 1);
    e.with_state_host(|s| s.reasoning_length_cut_count = 2);
    e.transition_to(LoopState::Running).unwrap();
    assert_eq!(reasoning_recovery(&e).effort.as_deref(), Some("low"));
    e.transition_to(LoopState::Failed).unwrap();
    assert_eq!(reasoning_recovery(&e), ReasoningRecovery::default());
    assert_eq!(e.with_state_host(|s| s.reasoning_length_cut_count), 0);
}

#[test]
fn a_rearm_clears_the_overrides() {
    let e = engine("direct");
    e.transition_to(LoopState::Running).unwrap();
    e.transition_to(LoopState::Completed).unwrap();
    step_reasoning(&e, 1);
    e.rearm().unwrap();
    assert_eq!(reasoning_recovery(&e), ReasoningRecovery::default());
}

#[tokio::test]
async fn the_snapshot_carries_the_overrides_and_a_resume_puts_them_back() {
    let source = engine("direct");
    step_reasoning(&source, 1);
    step_reasoning(&source, 2);
    let taken = snapshot_of(&source);
    assert_eq!(taken["reasoning_recovery_effort"], json!("low"));
    assert_eq!(taken["reasoning_recovery_thinking_enabled"], json!(false));

    let picked_up = engine("direct");
    let (drive, _pull) = NativeDrive::open();
    let cx = picked_up.call_cx(drive, DriveId::next());
    resume_from_snapshot(&picked_up, &cx, &taken).await.unwrap();
    assert_eq!(
        reasoning_recovery(&picked_up),
        ReasoningRecovery {
            thinking_enabled: Some(false),
            effort: Some("low".into()),
        }
    );
    assert_eq!(picked_up.effective_reasoning_effort(), "low");

    // A value of another type is no override (`isinstance` checks).
    let mut odd = taken.clone();
    odd.insert("reasoning_recovery_effort".into(), json!(3));
    odd.insert("reasoning_recovery_thinking_enabled".into(), json!("no"));
    let again = engine("direct");
    let (drive, _pull) = NativeDrive::open();
    let cx = again.call_cx(drive, DriveId::next());
    resume_from_snapshot(&again, &cx, &odd).await.unwrap();
    assert_eq!(reasoning_recovery(&again), ReasoningRecovery::default());
}
