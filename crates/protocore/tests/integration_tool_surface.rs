// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A turn with registered tools: the definitions `build_tool_surface` gives
//! are the ones the request carries and the advertisement names
//! (`query.py:2601`, `:5209-5240`), and the advertised names are what the
//! engine judges the round's calls against.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, start};
use protocore::contracts::types::{Message, MessageRole, StopReason, ToolDefinition};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::events::types::EventType;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig, TurnError};
use protocore::runtime::tool_deferral::{DeferralSlots, build_tool_surface};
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

fn engine_with_tools(llm: &InMemoryLLMProvider) -> QueryEngine {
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
    config.tool_rules_mark_key = "bench-key".into();
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    for name in ["Write", "Read"] {
        registry.register(&cx, Arc::new(Named(name))).unwrap();
    }
    engine
}

fn hello() -> Message {
    Message::text_message(MessageRole::User, "hello")
}

#[tokio::test]
async fn the_request_carries_the_surface_the_engine_built_and_advertises_it() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_response("hi", StopReason::EndTurn, 1, 1);
    let engine = engine_with_tools(&llm);
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();

    let calls = llm.calls();
    let RecordedCall::Native(request) = &calls[0] else {
        panic!("a native request")
    };
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    let built = build_tool_surface(&engine, &cx).unwrap();
    assert_eq!(request.tools, built);
    let names: Vec<&str> = request.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Read", "Write"]);

    let advert = events
        .iter()
        .find(|e| e.kind == EventType::ToolSurfaceAdvertised)
        .unwrap();
    assert_eq!(advert.payload["tool_names"], json!(["Read", "Write"]));
    assert_eq!(advert.payload["tool_count"], json!(2));
    let tools = advert.payload["tools"].as_array().unwrap();
    assert_eq!(tools[0]["name"], json!("Read"));
    // `Read` is one of the rc's forced pins (`tool_surface_forced_pins`).
    assert_eq!(tools[0]["sources"], json!(["forced_pin"]));
    assert_eq!(tools[0]["roles"], json!([]));

    let advertised = engine
        .slots()
        .with_unwitnessed(|slots: &mut DeferralSlots| slots.advertised_tool_names.clone())
        .unwrap();
    assert_eq!(
        advertised.into_iter().collect::<Vec<_>>(),
        ["Read".to_string(), "Write".to_string()]
    );
}

/// The convergence driver's hint is the request's forced tool when the
/// surface offers it (`query.py:5141-5163`), and is taken exactly once.
#[tokio::test]
async fn a_forced_tool_the_surface_offers_rides_on_the_request() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_response("hi", StopReason::EndTurn, 1, 1);
    let engine = engine_with_tools(&llm);
    engine.slots().with_unwitnessed(
        |state: &mut protocore::runtime::longfile_convergence::LongfileState| {
            state.set_force_next_tool("Write");
        },
    );
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let calls = llm.calls();
    let RecordedCall::Native(request) = &calls[0] else {
        panic!("a native request")
    };
    assert_eq!(request.extra["forced_tool_choice"], json!("Write"));
    let left = engine.slots().with_unwitnessed(
        |state: &mut protocore::runtime::longfile_convergence::LongfileState| {
            state.peek_force_next_tool().map(str::to_string)
        },
    );
    assert_eq!(left, None);
}

/// A run that owes its terminal call and answers in prose: the reference's
/// `TerminalNudgePolicy` nudges it or forces the call; the skeleton has no
/// such policy and says so instead of ending the run on the prose.
#[tokio::test]
async fn a_run_that_owes_its_terminal_call_is_refused_at_the_finish() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_response("144", StopReason::EndTurn, 1, 1);
    let engine = engine_with_tools(&llm);
    let mut config = (*engine.config()).clone();
    config.expected_terminal_tool = Some("Write".into());
    let mut update = Map::new();
    update.insert("terminal_tool_nudge_enabled".into(), json!(true));
    config.rc = Arc::new(
        protocore::contracts::runtime_constants::LoopConstants::default()
            .with_update(update)
            .unwrap(),
    );
    engine.set_config(config);
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    collect(&mut pull).await;
    match task.await.unwrap() {
        Err(TurnError::Unbuilt { area, what }) => {
            assert_eq!(area, "terminal");
            assert!(what.contains("TerminalNudgePolicy"), "{what}");
        }
        other => panic!("ended on the prose: {other:?}"),
    }
}
