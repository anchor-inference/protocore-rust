// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The run-level precondition progress (an engine slot) and the open
//! intents (a field of the state a re-arm keeps) are written by the
//! snapshot and put back by a resume (`query_engine.py:3298-3301`, `:3521`,
//! `:3963-3977`, `:4187-4192`).

#[path = "integration/harness.rs"]
pub mod harness;

use harness::{collect, rig, start};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::intent::{self, IntentRecord};
use protocore::runtime::query_engine::EngineSeams;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::rearm::rearm_state;
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::runtime::run_tool_preconditions::{self as preconditions, RunPreconditionState};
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

fn intent_of(call: &str) -> IntentRecord {
    let mut record = IntentRecord::new("op-1", "Send", call, vec!["res-1".into()], "never");
    intent::mark_pending_approval(&mut record);
    record.arguments_fingerprint = "fp".into();
    record
}

#[tokio::test]
async fn progress_and_open_intents_travel_through_a_snapshot() {
    let source = rig();
    source.llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let admitted = source
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&source.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let progress = RunPreconditionState {
        index: 1,
        calls: 2,
        attempts: 1,
        last_error: Some("boom".into()),
    };
    preconditions::set_state(&source.engine, progress.clone());
    source
        .engine
        .with_state_host(|s| s.open_intents = vec![intent_of("c-1")]);

    let taken = snapshot_of(&source.engine);
    assert_eq!(taken["tool_precondition_index"], json!(1));
    assert_eq!(taken["tool_precondition_calls"], json!(2));
    assert_eq!(taken["tool_precondition_attempts"], json!(1));
    assert_eq!(taken["tool_precondition_last_error"], json!("boom"));
    assert_eq!(taken["open_intents"][0]["state"], json!("PENDING_APPROVAL"));
    assert_eq!(taken["open_intents"][0]["idempotency_key"], json!("c-1:fp"));

    let picked_up = rig();
    let (drive, _pull) = NativeDrive::open();
    let cx = picked_up.engine.call_cx(drive, DriveId::next());
    resume_from_snapshot(&picked_up.engine, &cx, &taken)
        .await
        .unwrap();
    assert_eq!(preconditions::state(&picked_up.engine), progress);
    let restored = picked_up.engine.with_state_host(|s| s.open_intents.clone());
    // `from_dict` keeps the key the record carried (`_key`).
    let mut expected = intent_of("c-1");
    expected.key = "c-1:fp".into();
    assert_eq!(restored, vec![expected]);
}

#[test]
fn a_rearm_keeps_the_open_intents_and_drops_the_progress() {
    let engine = rig().engine;
    preconditions::set_state(
        &engine,
        RunPreconditionState {
            index: 1,
            ..RunPreconditionState::default()
        },
    );
    engine.with_state_host(|s| {
        s.open_intents = vec![intent_of("c-2")];
        rearm_state(s);
    });
    engine.slots().clear();
    assert_eq!(
        engine.with_state_host(|s| s.open_intents.clone()),
        vec![intent_of("c-2")]
    );
    assert_eq!(
        preconditions::state(&engine),
        RunPreconditionState::default()
    );
}
