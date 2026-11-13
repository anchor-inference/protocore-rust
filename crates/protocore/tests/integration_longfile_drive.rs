// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_maybe_drive_longfile_convergence` at a turn's end: a stalled file
//! below the floor forces the next tool (the INCOMPLETE continue message,
//! the hint the forced-tool slot takes, the forced-round charge, a
//! `state_changed`); under the wind-down's terminal-only latch, or with no
//! single tool named for the role, nothing is forced and nothing charged.

#[path = "integration/harness.rs"]
pub mod harness;

use harness::{collect, rig, start};
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{
    Message, MessageRole, SYNTHETIC_RECOVERY_LONGFILE_CONTINUE, SYNTHETIC_RECOVERY_METADATA_KEY,
    StopReason,
};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::longfile_convergence::LongfileState;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use protocore::runtime::soft_stop::{STAGE_WITHDRAWN, SoftStopState};
use serde_json::Value;

const PATH: &str = "out.md";

fn engine(roles: ToolRoleMap) -> (QueryEngine, harness::Rig) {
    let base = rig();
    let mut config = (*base.engine.config()).clone();
    config.tool_roles = roles;
    let engine = QueryEngine::new(config, (*base.engine.ports()).clone()).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(base.snapshots.clone()),
        ..EngineSeams::default()
    });
    // A file well below the floor, cut once, one quiet turn behind it: the
    // turn about to end is the second without bytes, a stall.
    engine
        .slots()
        .with_unwitnessed(|state: &mut LongfileState| {
            state.active_path = Some(PATH.to_owned());
            state.active_file_bytes = 100;
            state.truncated_paths.insert(PATH.to_owned());
        });
    engine.with_state_host(|s| s.turns_since_last_byte_adding_mutation = 1);
    (engine, base)
}

fn appends() -> ToolRoleMap {
    ToolRoleMap::declare(
        [("AppendFile".to_owned(), vec![ToolRole::AppendsPath])],
        [(ToolArgumentSlot::Path, vec!["path".to_owned()])],
    )
}

async fn turn(engine: &QueryEngine, rig: &harness::Rig, answers: usize) -> Vec<TurnEvent> {
    for _ in 0..answers {
        rig.llm.queue_response("done", StopReason::EndTurn, 1, 1);
    }
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "write it")))
        .unwrap();
    let (mut pull, task) = start(engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    events
}

fn continues(engine: &QueryEngine) -> usize {
    engine
        .history()
        .iter()
        .filter(|m| {
            m.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
                == Some(&Value::from(SYNTHETIC_RECOVERY_LONGFILE_CONTINUE))
        })
        .count()
}

fn reasons(events: &[TurnEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.kind == EventType::StateChanged)
        .filter_map(|e| e.payload.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

fn forced_appends(engine: &QueryEngine) -> i64 {
    engine
        .slots()
        .with_unwitnessed(|state: &mut LongfileState| state.forced_appends)
}

#[tokio::test]
async fn a_stall_below_the_floor_forces_an_append() {
    let (engine, rig) = engine(appends());
    let events = turn(&engine, &rig, 2).await;
    assert!(
        reasons(&events)
            .iter()
            .any(|r| r == "longfile_forced_append"),
        "{:?}",
        reasons(&events)
    );
    assert!(continues(&engine) >= 1);
    assert!(forced_appends(&engine) >= 1);
    // The forced round was asked for.
    assert!(rig.llm.call_count() >= 2);
}

#[tokio::test]
async fn no_single_tool_for_the_role_forces_nothing() {
    let (engine, rig) = engine(ToolRoleMap::default());
    let events = turn(&engine, &rig, 1).await;
    assert!(
        !reasons(&events)
            .iter()
            .any(|r| r.starts_with("longfile_forced"))
    );
    assert_eq!(continues(&engine), 0);
    assert_eq!(forced_appends(&engine), 0);
    assert_eq!(rig.llm.call_count(), 1);
}

#[tokio::test]
async fn under_the_terminal_only_latch_nothing_is_forced_but_the_clock_runs() {
    let (engine, rig) = engine(appends());
    engine
        .slots()
        .with_unwitnessed(|state: &mut SoftStopState| state.stage = STAGE_WITHDRAWN.to_owned());
    let events = turn(&engine, &rig, 1).await;
    assert!(
        !reasons(&events)
            .iter()
            .any(|r| r.starts_with("longfile_forced"))
    );
    assert_eq!(continues(&engine), 0);
    assert_eq!(forced_appends(&engine), 0);
    assert!(engine.with_state_host(|s| s.turns_since_last_byte_adding_mutation) >= 2);
}
