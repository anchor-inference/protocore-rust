// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A run the model finishes of its own accord during a wind-down: the
//! `soft_stop_finalized` state change, then a `message_stop` that names the
//! wind-down. The expected events are the pin's for the same run: a text
//! turn whose consumer starts the wind-down (`soft_stop.enter(engine,
//! cause_name="deadline")`) right after the first event.

#[path = "integration/harness.rs"]
pub mod harness;

use harness::{kinds, rig, start};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::soft_stop;
use serde_json::{Value, json};

fn payload(event: &TurnEvent) -> Value {
    Value::Object(event.payload.clone())
}

#[tokio::test]
async fn a_voluntary_finish_during_a_wind_down_closes_as_the_pins_soft_stop() {
    let rig = rig();
    rig.llm
        .queue_response("hi there", StopReason::EndTurn, 0, 0);
    let admitted = rig
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let mut events = Vec::new();
    // The drive is lockstep: holding the first event holds the turn.
    events.push(pull.next().await.unwrap());
    let entered = soft_stop::enter(&rig.engine, "deadline", "", None).unwrap();
    assert_eq!(
        entered.iter().map(payload).collect::<Vec<_>>(),
        [
            json!({"from": "running", "to": "running", "reason": "soft_stop_notified",
                   "soft_stop_cause": "deadline"}),
            json!({"from": "running", "to": "running", "reason": "soft_stop_tools_withdrawn",
                   "soft_stop_cause": "deadline", "allowed_tools": []}),
        ]
    );
    while let Some(event) = pull.next().await {
        events.push(event);
    }
    task.await.unwrap().unwrap();

    assert_eq!(
        kinds(&events),
        [
            "state_changed",
            "hook_fired",
            "message_start",
            "tool_surface_advertised",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "state_changed",
            "message_stop"
        ]
    );
    // The surface advertised after the wind-down withdrew the tools.
    let mut advert = events[3].payload.clone();
    assert!(
        advert
            .remove("tool_surface_described")
            .unwrap()
            .is_boolean()
    );
    assert_eq!(
        Value::Object(advert),
        json!({
            "turn_id": "turn-r-1-1", "tool_count": 0, "tool_names": [],
            "tool_surface_digest": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "discovered_tool_names": [], "configured_pinned_tool_names": [],
            "forced_pinned_tool_names": [], "deferred_tool_groups": [], "deferred_tool_count": 0,
            "tool_deferral_reasons": [], "tool_groups": [], "retrieval_top_k": 0,
            "argument_names": {}, "tools": [],
        })
    );
    assert_eq!(
        payload(&events[7]),
        json!({"from": "running", "to": "running", "reason": "soft_stop_finalized",
               "soft_stop_cause": "deadline", "has_final_answer": true})
    );
    assert_eq!(
        payload(&events[8]),
        json!({
            "turn_id": "turn-r-1-1", "stop_reason": "soft_stop",
            "tokens_used": {"input": 0, "output": 0, "total": 0, "cache_read": 0, "cache_creation": 0},
            "cache_hit_rate": 0.0, "has_final_answer": true, "refused_tool_calls_count": 0,
            "soft_stop_cause": "deadline",
            "outcome": "wound_down", "cause": {"kind": "deadline", "detail": "", "failure": null},
            "leftover_queued": [], "recoverable_after": null,
        })
    );
    assert_eq!(rig.engine.state(), LoopState::Completed);
}

#[tokio::test]
async fn a_voluntary_finish_without_a_wind_down_is_an_end_turn() {
    let rig = rig();
    rig.llm
        .queue_response("hi there", StopReason::EndTurn, 0, 0);
    let admitted = rig
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = harness::collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.kind.as_str(), "message_stop");
    assert_eq!(last.payload["stop_reason"], json!("end_turn"));
    assert!(
        !events
            .iter()
            .any(|e| e.payload.get("reason") == Some(&json!("soft_stop_finalized")))
    );
}
