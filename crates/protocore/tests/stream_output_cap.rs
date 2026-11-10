// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A round the output cap cut mid-prose (`finish_reason="length"`) on the
//! native turn: it is resumed with the core's resume prompt
//! (`OutputCapRecoveryPolicy`, `query.py:13813`) and, past
//! `max_output_recovery_rounds`, ends on `output_length_exhausted`.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, rig, start};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use protocore::runtime::turn_policies::output_cap::RESUME_PROMPT;
use serde_json::{Value, json};

fn engine(rounds: i64) -> (QueryEngine, harness::Rig) {
    let base = rig();
    let mut config = (*base.engine.config()).clone();
    let Value::Object(update) = json!({
        "max_output_recovery_rounds": rounds,
        "soft_stop_enabled": false,
    }) else {
        unreachable!()
    };
    config.rc = Arc::new(config.rc.with_update(update).unwrap());
    let engine = QueryEngine::new(config, (*base.engine.ports()).clone()).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(base.snapshots.clone()),
        ..EngineSeams::default()
    });
    (engine, base)
}

async fn turn(engine: &QueryEngine) -> Vec<TurnEvent> {
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "write it")))
        .unwrap();
    let (mut pull, task) = start(engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    events
}

fn reasons(events: &[TurnEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.kind == EventType::StateChanged)
        .filter_map(|e| e.payload.get("reason").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn a_round_cut_mid_prose_is_resumed_and_the_run_completes() {
    let (engine, rig) = engine(3);
    rig.llm
        .queue_response("The first half of", StopReason::MaxTokens, 1, 1);
    rig.llm
        .queue_response(" the answer.", StopReason::EndTurn, 1, 1);
    let events = turn(&engine).await;
    assert!(
        reasons(&events)
            .iter()
            .any(|r| r == "max_output_token_recovery"),
        "{:?}",
        reasons(&events)
    );
    assert_eq!(engine.state(), LoopState::Completed);
    assert_eq!(rig.llm.call_count(), 2);
    let resumed = engine
        .history()
        .iter()
        .any(|m| m.role == MessageRole::User && m.text() == RESUME_PROMPT);
    assert!(resumed);
}

#[tokio::test]
async fn past_the_bound_the_run_ends_on_output_length_exhausted() {
    let (engine, rig) = engine(1);
    for _ in 0..3 {
        rig.llm.queue_response("cut", StopReason::MaxTokens, 1, 1);
    }
    let events = turn(&engine).await;
    assert_eq!(engine.state(), LoopState::Failed);
    let kinds: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EventType::Error)
        .map(|e| e.payload["kind"].clone())
        .collect();
    assert_eq!(kinds.last(), Some(&json!("output_length_exhausted")));
    assert_eq!(rig.llm.call_count(), 2);
}
