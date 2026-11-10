// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `run_mode="deep"`: the strategy's plan call before the action
//! (`query.py:2667-2682`, `loop_strategies.py:DeepStrategy`). The plan call
//! is the turn's first request, forced onto the `Plan` tool over a plan-only
//! surface; its usage joins the run's; a malformed plan degrades to the
//! shared loop with nothing recorded.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, start};
use protocore::contracts::types::{Message, MessageRole, StopReason, ToolDefinition};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::events::types::EventType;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider, RecordedCall,
};
use serde_json::{Map, Value, json};

struct Named(&'static str);

impl Tool for Named {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok(self.0.to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": self.0,
            "description": format!("{} tool", self.0),
            "parameters": {"type": "object", "properties": {}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        _: protocore::ports::contract::ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, protocore::ports::contract::ToolResult> {
        ready(Err(PortError::exception(
            ["builtins.NotImplementedError"],
            "unused",
        )))
    }
}

fn deep_engine(llm: &InMemoryLLMProvider) -> QueryEngine {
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
    config.run_mode = "deep".into();
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry.register(&cx, Arc::new(Named("Read"))).unwrap();
    engine
}

fn requests(llm: &InMemoryLLMProvider) -> Vec<Arc<protocore::contracts::llm::LLMRequest>> {
    llm.calls()
        .into_iter()
        .filter_map(|call| match call {
            RecordedCall::Native(request) => Some(request),
            RecordedCall::Host(_) => None,
        })
        .collect()
}

#[tokio::test]
async fn a_malformed_plan_degrades_to_the_shared_loop() {
    let llm = InMemoryLLMProvider::new();
    let plan = json!({"plan": "nope"});
    llm.queue_tool_call_response("p1", "Plan", plan.as_object(), "", 7);
    llm.queue_response("acted", StopReason::EndTurn, 0, 0);
    let engine = deep_engine(&llm);
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();

    assert!(!events.iter().any(|e| e.kind == EventType::ReasoningStep));
    let sent = requests(&llm);
    assert_eq!(sent.len(), 2);
    let plan_call = &sent[0];
    assert_eq!(
        plan_call
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["Plan"]
    );
    assert_eq!(plan_call.extra["forced_tool_choice"], json!("Plan"));
    assert_eq!(plan_call.extra["enable_thinking"], json!(true));
    let action = &sent[1];
    assert_eq!(
        action
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["Read"]
    );
    // Nothing was recorded: the action sees the user's message alone.
    assert_eq!(action.messages.len(), 1);
    // The plan call's usage is the run's.
    assert_eq!(engine.total_usage().input_tokens, 7);
    assert_eq!(engine.history().len(), 2);
}
