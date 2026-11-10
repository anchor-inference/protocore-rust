// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What `tool_deferral` keeps on the engine is one part of the state
//! (`DeferralState`): set up by the constructor (`query_engine.py:1853-1884`),
//! kept by a re-arm, written by the snapshot and put back by a resume
//! (`:3478-3488`, `:4237-4245`).

#[path = "integration/harness.rs"]
pub mod harness;

use harness::{collect, rig, start};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::EngineSeams;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::config::DiscoveredTool;
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use serde_json::{Map, Value, json};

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
fn the_constructor_takes_the_hosts_seed() {
    let base = rig();
    let mut config = (*base.engine.config()).clone();
    config.discovered_tools = vec![
        DiscoveredTool::Name("Read".into()),
        DiscoveredTool::Name("Grep".into()),
    ];
    config.loaded_tool_groups = vec!["files".into()];
    let engine = QueryEngine::new(config, (*base.engine.ports()).clone()).unwrap();
    let (seeded, pending, mark) = engine.with_state_host(|s| {
        (
            s.deferral.seeded_tool_names.clone(),
            s.deferral.pending_seed_tool_groups.clone(),
            s.deferral.tool_rules_mark.clone(),
        )
    });
    assert_eq!(seeded, vec!["Read".to_string(), "Grep".to_string()]);
    assert_eq!(pending, vec!["files".to_string()]);
    assert_eq!(
        mark,
        base.engine
            .with_state_host(|s| s.deferral.tool_rules_mark.clone())
    );
}

#[test]
fn without_a_seed_there_is_nothing_to_announce() {
    let engine = rig().engine;
    engine.with_state_host(|s| {
        assert!(s.deferral.seeded_tool_names.is_empty());
        assert!(s.deferral.pending_seed_tool_groups.is_empty());
    });
}

#[tokio::test]
async fn the_rules_given_travel_sorted_and_come_back_on_a_resume() {
    let source = rig();
    source.llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let admitted = source
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&source.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    source.engine.with_state_host(|s| {
        s.deferral.tool_group_rules_given = ["web".to_string(), "files".to_string()]
            .into_iter()
            .collect();
        s.deferral.seeded_tool_names = vec!["Read".into()];
        s.deferral.pending_seed_tool_groups = vec!["files".into()];
    });
    let taken = snapshot_of(&source.engine);
    assert_eq!(taken["tool_group_rules_given"], json!(["files", "web"]));

    let picked_up = rig();
    let (drive, _pull) = NativeDrive::open();
    let cx = picked_up.engine.call_cx(drive, DriveId::next());
    resume_from_snapshot(&picked_up.engine, &cx, &taken)
        .await
        .unwrap();
    picked_up.engine.with_state_host(|s| {
        assert_eq!(
            s.deferral.tool_group_rules_given.iter().collect::<Vec<_>>(),
            ["files", "web"]
        );
        // A resume is not a seed.
        assert!(s.deferral.seeded_tool_names.is_empty());
        assert!(s.deferral.pending_seed_tool_groups.is_empty());
        assert!(s.deferral.tool_deferral_key.is_none());
    });
    assert_eq!(
        snapshot_of(&picked_up.engine)["tool_group_rules_given"],
        json!(["files", "web"])
    );
}

#[test]
fn a_rearm_keeps_the_deferral_state() {
    let engine = rig().engine;
    engine.with_state_host(|s| {
        s.deferral.tool_group_rules_given = ["files".to_string()].into_iter().collect();
        s.deferral.catalogue_takes_loaded_rules = true;
    });
    engine.transition_to(LoopState::Running).unwrap();
    engine.transition_to(LoopState::Completed).unwrap();
    engine.rearm().unwrap();
    engine.with_state_host(|s| {
        assert!(s.deferral.tool_group_rules_given.contains("files"));
        assert!(s.deferral.catalogue_takes_loaded_rules);
    });
}

#[tokio::test]
async fn the_broken_tools_travel_with_the_snapshot() {
    let source = rig();
    source.engine.with_state_host(|s| {
        s.circuit_broken_tools = ["Edit".to_string(), "Bash".to_string()]
            .into_iter()
            .collect();
    });
    let mut taken = snapshot_of(&source.engine);
    assert_eq!(taken["circuit_broken_tools"], json!(["Bash", "Edit"]));
    // Only the string entries of a list are read back.
    taken.insert("circuit_broken_tools".into(), json!(["Bash", 3]));
    let picked_up = rig();
    let (drive, _pull) = NativeDrive::open();
    let cx = picked_up.engine.call_cx(drive, DriveId::next());
    resume_from_snapshot(&picked_up.engine, &cx, &taken)
        .await
        .unwrap();
    assert_eq!(
        picked_up
            .engine
            .with_state_host(|s| s.circuit_broken_tools.clone()),
        ["Bash".to_string()].into_iter().collect()
    );
}
