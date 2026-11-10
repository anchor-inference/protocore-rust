// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The turn start's outcome replay and discard over an outcome store
//! (`query.py:11349`, `:11433`): a finished record is placed as the result
//! of the call it answers, a started one moves the call's intent to in
//! flight, and every record history answers is forgotten.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::rig;
use protocore::contracts::tool_outcome::{ToolInvocationRecord, ToolInvocationState};
use protocore::contracts::types::{ContentBlock, Message, MessageRole, ToolUseBlock};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::ToolOutcomeStore;
use protocore::runtime::intent;
use protocore::runtime::query::dispatch::{
    discard_answered_tool_outcomes, replay_recorded_tool_outcomes,
};
use protocore::runtime::query_engine::snapshot::EngineSnapshot;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use protocore::runtime::tool_outcomes::InMemoryToolOutcomeStore;
use serde_json::json;

fn engine_with(store: Arc<InMemoryToolOutcomeStore>) -> QueryEngine {
    let base = rig();
    let mut ports = (*base.engine.ports()).clone();
    ports.tool_outcome_store = Some(store);
    let engine = QueryEngine::new((*base.engine.config()).clone(), ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    engine
}

fn batch(engine: &QueryEngine, ids: &[&str]) {
    let uses = ids
        .iter()
        .map(|id| {
            ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: (*id).into(),
                name: "Send".into(),
                arguments_json: "{}".into(),
            })
        })
        .collect();
    engine.set_history(
        vec![
            Message::text_message(MessageRole::User, "go"),
            Message::new(MessageRole::Assistant, uses),
        ]
        .into(),
    );
}

fn record(call: &str, finished: bool) -> ToolInvocationRecord {
    let config = rig().engine.config();
    ToolInvocationRecord {
        invocation_id: format!("inv-{call}"),
        tenant_id: config.tenant_id.clone(),
        run_id: config.run_id.clone(),
        tool_call_id: call.into(),
        tool_name: "Send".into(),
        arguments_digest: intent::fingerprint_arguments("Send", &json!({})),
        step: 0,
        repeat_safe: false,
        state: if finished {
            ToolInvocationState::Finished
        } else {
            ToolInvocationState::Started
        },
        outcome: finished.then(|| {
            json!({"kind": "tool_result", "tool_call_id": call, "content": "sent"})
                .as_object()
                .cloned()
                .unwrap()
        }),
    }
}

fn answered(engine: &QueryEngine) -> Vec<String> {
    engine
        .history()
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => Some(r.tool_call_id.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn finished_records_are_placed_and_started_ones_go_in_flight() {
    let store = Arc::new(InMemoryToolOutcomeStore::new());
    store.put_finished(record("c", true));
    store.put_started(record("b", false));
    store.put_finished(record("a", true));
    // A record whose arguments differ answers no call.
    let mut other = record("z", true);
    other.arguments_digest = "different".into();
    store.put_finished(other);
    let engine = engine_with(store.clone());
    batch(&engine, &["a", "b", "c", "z"]);

    let (drive, mut pull) = NativeDrive::open();
    let mut cx = engine.call_cx(drive.clone(), DriveId::next());
    drop(drive);
    // The events go to the consumer as the turn yields them.
    let consumer = tokio::spawn(async move {
        let mut kinds = Vec::new();
        while let Some(event) = pull.next().await {
            kinds.push(event.kind.as_str());
        }
        kinds
    });
    replay_recorded_tool_outcomes(&engine, &mut cx)
        .await
        .unwrap();

    assert_eq!(answered(&engine), ["a", "c"]);
    let intents = engine.with_state_host(|s| s.open_intents.clone());
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].tool_call_id, "b");
    assert_eq!(intents[0].state, intent::DISPATCHED);

    discard_answered_tool_outcomes(&engine, &mut cx)
        .await
        .unwrap();
    let config = engine.config();
    let left: Vec<String> = store
        .list_run(&cx, &config.tenant_id, &config.run_id)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.tool_call_id)
        .collect();
    assert_eq!(left, ["b"]);
    drop(cx);
    let kinds = consumer.await.unwrap();
    assert_eq!(
        kinds.iter().filter(|k| **k == "tool_result").count(),
        2,
        "{kinds:?}"
    );
}
