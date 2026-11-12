// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Time spent running tools is not time the model was silent: the idle
//! watchdog wraps each provider call alone, so a tool that runs far longer
//! than the idle budget between two calls leaves both calls their whole
//! budget. Driven on tokio's paused clock, so the "200 s" tool costs
//! nothing.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::time::Duration;

use harness::{collect, start};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, ToolDefinition, ToolResult,
};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, native};
use protocore::runtime::events::types::EventType;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

/// A tool that takes `delay` before it answers.
struct Slow {
    delay: Duration,
    calls: Arc<LevelLock<usize>>,
}

impl Tool for Slow {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Exec".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Exec",
            "description": "Exec tool",
            "parameters": {"type": "object", "properties": {"v": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        _arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        self.calls.with(|c| *c += 1);
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let delay = self.delay;
        native(async move {
            tokio::time::sleep(delay).await;
            Ok(ToolResult::new(call_id, "built"))
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_tool_longer_than_the_idle_budget_does_not_count_against_the_next_call() {
    let llm = InMemoryLLMProvider::new();
    let Value::Object(args) = json!({"v": "x"}) else {
        unreachable!()
    };
    llm.queue_tool_call_response("call-1", "Exec", Some(&args), "", 0);
    llm.queue_response("all built", StopReason::EndTurn, 1, 1);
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
    config.rc = Arc::new(LoopConstants {
        llm_stream_idle_timeout_seconds: 90.0,
        tool_timeout_seconds: 600,
        ..LoopConstants::default()
    });
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let calls = Arc::new(LevelLock::new(Level::Cell, 0usize));
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry
        .register(
            &cx,
            Arc::new(Slow {
                delay: Duration::from_secs(200),
                calls: calls.clone(),
            }),
        )
        .unwrap();

    let began = tokio::time::Instant::now();
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "build it")))
        .unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();

    assert!(began.elapsed() >= Duration::from_secs(200));
    assert_eq!(calls.with(|c| *c), 1);
    assert_eq!(llm.call_count(), 2);
    let answered = engine.history().iter().any(|m| {
        m.content_blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::Text(t) if t.text.contains("all built")))
    });
    assert!(answered, "the second call's answer is in the history");
    assert!(!events.iter().any(|e| {
        e.kind == EventType::StateChanged
            && e.payload.get("error_class") == Some(&json!("llm_stream_idle"))
    }));
}
