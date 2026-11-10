// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_run_compaction` (`query.py:2856`) on the native turn: a history over the
//! trigger at the start of the turn is compacted between `compacting` and
//! `running`, the started and completed events frame the pass, and a pass
//! with nothing eligible is not opened at all.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, rig, start};
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, TextBlock, ToolResultBlock, ToolUseBlock,
};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use serde_json::{Value, json};

fn engine(window: i64) -> (QueryEngine, harness::Rig) {
    let base = rig();
    let mut config = (*base.engine.config()).clone();
    let update = json!({
        "model_context_window": window,
        "tool_result_stale_trim_enabled": false,
        "tool_result_split_enabled": false,
        "tool_result_image_keep": null,
    });
    let Value::Object(update) = update else {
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

/// Two rounds of large reads, answered.
fn read_rounds() -> Vec<Message> {
    let mut out = vec![Message::text_message(MessageRole::User, "Refactor main.py")];
    for round in 0..2 {
        let id = format!("c{round}");
        out.push(Message::new(
            MessageRole::Assistant,
            vec![
                ContentBlock::Text(TextBlock::new(format!("round {round}"))),
                ContentBlock::ToolUse(ToolUseBlock {
                    tool_call_id: id.clone(),
                    name: "Read".into(),
                    arguments_json: r#"{"path": "/srv/app/main.py"}"#.into(),
                }),
            ],
        ));
        let body: String = (0..600).map(|i| format!("line {i} value=v{i}\n")).collect();
        out.push(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new(id, body))],
        ));
    }
    out.push(Message::text_message(
        MessageRole::Assistant,
        "done reading",
    ));
    out
}

async fn turn(engine: &QueryEngine, rig: &harness::Rig) -> Vec<TurnEvent> {
    rig.llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "go on")))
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

fn of(events: &[TurnEvent], kind: EventType) -> Vec<&TurnEvent> {
    events.iter().filter(|e| e.kind == kind).collect()
}

#[tokio::test]
async fn a_history_over_the_trigger_is_compacted_before_the_turn() {
    let (engine, rig) = engine(8_192);
    engine.set_history(read_rounds().into());
    let before = engine.estimate_history(&engine.history()).calibrated;
    let events = turn(&engine, &rig).await;

    let reasons = reasons(&events);
    let triggered = reasons
        .iter()
        .position(|r| r == "compaction_triggered:routine")
        .expect("the pass opened");
    let completed = reasons
        .iter()
        .position(|r| r == "compaction_completed")
        .expect("the pass closed");
    assert!(triggered < completed);

    let started = of(&events, EventType::CompactionStarted);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].payload["reason"], json!("routine"));
    // The history the pass saw holds the turn's own message too.
    let tokens_before = started[0].payload["tokens_before"].as_i64().unwrap();
    assert!(tokens_before > before);
    let done = of(&events, EventType::CompactionCompleted);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].payload["reason"], json!("routine"));
    let after = engine.estimate_history(&engine.history()).calibrated;
    assert!(after < tokens_before, "{after} >= {tokens_before}");
    assert_eq!(engine.with_state_host(|s| s.last_observed_prompt_tokens), 0);
}

#[tokio::test]
async fn a_history_under_the_trigger_opens_no_pass() {
    let (engine, rig) = engine(1_000_000);
    engine.set_history(read_rounds().into());
    let events = turn(&engine, &rig).await;
    assert!(of(&events, EventType::CompactionStarted).is_empty());
    assert!(!reasons(&events).iter().any(|r| r.starts_with("compaction")));
}
