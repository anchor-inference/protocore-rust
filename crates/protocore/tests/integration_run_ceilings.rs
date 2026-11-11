// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The bounds of a run in the native turn: a model that calls a tool on
//! every message is stopped by the cumulative tool-call budget (through the
//! wind-down) and by the turn cap, instead of running for as long as it
//! keeps calling.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::time::Duration;

use harness::{collect, start};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole, ToolDefinition, ToolResult};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

/// Messages the scripted model has queued: far more than any bound lets a
/// run use, so a run that ignores its bounds is seen making them.
const SCRIPTED_MESSAGES: usize = 64;
/// How long a bounded run may take; an unbounded one is cut here.
const RUN_DEADLINE: Duration = Duration::from_secs(20);

struct Read;

impl Tool for Read {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Read".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Read",
            "description": "read",
            "parameters": {"type": "object", "properties": {"x": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        _arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        ready(Ok(ToolResult::new(call_id, "read-ok".to_owned())))
    }
}

fn engine_with(llm: &InMemoryLLMProvider, rc: LoopConstants) -> QueryEngine {
    let registry = Arc::new(ToolRegistry::new(LexiconChoice::Off, None));
    let ports = Ports::new(
        Arc::new(llm.clone()),
        registry.clone(),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    config.rc = Arc::new(rc);
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry.register(&cx, Arc::new(Read)).unwrap();
    engine
}

/// A model that calls `Read` on every message it is asked for.
fn always_calling() -> InMemoryLLMProvider {
    let llm = InMemoryLLMProvider::new();
    let Value::Object(args) = json!({"x": "a"}) else {
        unreachable!()
    };
    for n in 1..=SCRIPTED_MESSAGES {
        llm.queue_tool_call_response(&format!("toolu_{n}"), "Read", Some(&args), "", 0);
    }
    llm
}

fn plain_rc() -> LoopConstants {
    LoopConstants {
        model_context_window: 4_096,
        tool_result_stale_trim_enabled: false,
        tool_result_split_enabled: false,
        tool_result_image_keep: None,
        ..LoopConstants::default()
    }
}

async fn run(engine: &QueryEngine) -> Vec<TurnEvent> {
    let admitted = engine
        .admit(Some(Message::text_message(
            MessageRole::User,
            "do the work",
        )))
        .unwrap();
    let (mut pull, task) = start(engine, admitted);
    let events = tokio::time::timeout(RUN_DEADLINE, collect(&mut pull))
        .await
        .expect("the run ends within its bounds");
    task.await.unwrap().unwrap();
    events
}

fn final_stop(events: &[TurnEvent]) -> &Value {
    &events
        .iter()
        .rev()
        .find(|e| e.kind == EventType::MessageStop)
        .expect("a message_stop")
        .payload["stop_reason"]
}

fn reasons(events: &[TurnEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.kind == EventType::StateChanged)
        .filter_map(|e| e.payload.get("reason").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn the_tool_call_budget_winds_the_run_down_and_an_unanswered_wind_down_fails() {
    let llm = always_calling();
    let engine = engine_with(
        &llm,
        LoopConstants {
            leader_tool_call_soft_cap: 1,
            soft_stop_max_turns: 1,
            ..plain_rc()
        },
    );
    let events = run(&engine).await;

    assert_eq!(final_stop(&events), &json!("soft_stop"));
    assert_eq!(engine.state(), LoopState::Failed);
    let reasons = reasons(&events);
    assert!(
        reasons.iter().any(|r| r == "soft_stop_exhausted"),
        "{reasons:?}"
    );
    // One message with the call, then the wind-down's one turn.
    assert_eq!(llm.call_count(), 2);
}

#[tokio::test]
async fn the_turn_cap_ends_the_run_failed_when_the_wind_down_is_off() {
    let llm = always_calling();
    let engine = engine_with(
        &llm,
        LoopConstants {
            max_turns_per_run: 2,
            soft_stop_enabled: false,
            ..plain_rc()
        },
    );
    let events = run(&engine).await;

    assert_eq!(final_stop(&events), &json!("max_turns"));
    assert_eq!(engine.state(), LoopState::Failed);
    assert!(reasons(&events).iter().any(|r| r == "max_turns_exhausted"));
    assert_eq!(llm.call_count(), 2);
}
