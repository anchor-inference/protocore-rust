// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An approved call whose safety policy asks for approval again on the
//! preapproved pass: the resume entries forward its `tool_call_pending` as
//! it is and park nothing (`async for evt in _dispatch_tool(...): yield
//! evt`), so the resumed drive completes with no wait left and no snapshot
//! carries a wait the reference never parked.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::collect;
use indexmap::IndexMap;
use protocore::contracts::interrupt::{InterruptDecision, InterruptResolution};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole, StopReason, ToolDefinition, ToolResult};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{
    EngineSeams, QueryEngine, QueryEngineConfig, SnapshotSource, TurnError,
};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

/// The entries of `integration_history_run_boundary.rs`'s registry that a
/// test of this file pins: each is a function that reaches the session
/// transcript and answers about one run, and the registry names the test
/// back. The two sides must agree.
#[allow(
    dead_code,
    reason = "read as text by integration_history_run_boundary.rs"
)]
const PINNED_ENTRIES: &[(&str, &[&str])] = &[(
    "a_second_approval_on_the_resumed_call_completes_and_parks_nothing",
    &[
        "runtime/query/resume.rs::apply_updated_input",
        "runtime/query/resume.rs::assert_history_has_matching_pending_tool_use",
        "runtime/query/resume.rs::tool_call_from_history",
    ],
)];

/// A sandbox tool: with no command spelling declared, the shell safety
/// policy sends every call of it for approval, preapproved or not.
struct Sandbox {
    calls: Arc<LevelLock<usize>>,
}

impl Tool for Sandbox {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Sandbox".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Sandbox",
            "description": "runs a command",
            "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn side_effect_class(&self, _: &CallCx) -> Result<Option<String>, PortError> {
        Ok(Some("sandbox".to_owned()))
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        _: ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        self.calls.with(|c| *c += 1);
        ready(Ok(ToolResult::new("", "ran")))
    }
}

/// Every snapshot taken: how many waits the engine held at that moment.
struct WaitsAtSnapshot(LevelLock<Vec<usize>>);

impl WaitsAtSnapshot {
    fn new() -> Self {
        Self(LevelLock::new(Level::Cell, Vec::new()))
    }
}

impl SnapshotSource for WaitsAtSnapshot {
    fn snapshot(&self, engine: &QueryEngine) -> Result<Value, TurnError> {
        let waits = engine.pending_interrupts().len();
        self.0.with(|w| w.push(waits));
        Ok(json!({"waits": waits}))
    }
}

#[tokio::test]
async fn a_second_approval_on_the_resumed_call_completes_and_parks_nothing() {
    let llm = InMemoryLLMProvider::new();
    let Value::Object(args) = json!({"cmd": "ls"}) else {
        unreachable!()
    };
    llm.queue_tool_call_response("call-1", "Sandbox", Some(&args), "", 0);
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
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
    config.rc = Arc::new(LoopConstants {
        tool_result_stale_trim_enabled: false,
        tool_result_split_enabled: false,
        tool_result_image_keep: None,
        ..LoopConstants::default()
    });
    let engine = QueryEngine::new(config, ports).unwrap();
    let snapshots = Arc::new(WaitsAtSnapshot::new());
    engine.set_seams(EngineSeams {
        snapshot: Some(snapshots.clone()),
        ..EngineSeams::default()
    });
    let calls = Arc::new(LevelLock::new(Level::Cell, 0));
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry
        .register(
            &cx,
            Arc::new(Sandbox {
                calls: calls.clone(),
            }),
        )
        .unwrap();
    drop(cx);

    // The first pass parks the call for approval.
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "run ls")))
        .unwrap();
    let (mut pull, task) = harness::start(&engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(engine.state(), LoopState::Awaiting);
    let waits = engine.pending_interrupts();
    assert_eq!(waits.len(), 1);
    let parked_snapshots = snapshots.0.with(|w| w.len());

    // Approved: the safety policy asks again on the preapproved pass.
    let mut resolutions = IndexMap::new();
    resolutions.insert(
        waits[0].interrupt_id.clone(),
        InterruptResolution::new(waits[0].interrupt_id.clone(), InterruptDecision::Approve),
    );
    let (drive, mut pull) = NativeDrive::open();
    let mut cx = engine.call_cx(drive, DriveId::next());
    let events = tokio::spawn(async move { collect(&mut pull).await });
    let engine_for_resume = engine.clone();
    protocore::runtime::query::resume::resume_interrupts(
        &engine_for_resume,
        &mut cx,
        &resolutions,
        false,
    )
    .await
    .unwrap();
    drop(cx);
    let events = events.await.unwrap();

    assert_eq!(engine.state(), LoopState::Completed);
    assert!(engine.pending_interrupts().is_empty());
    assert_eq!(calls.with(|c| *c), 0, "the call is held again, not run");
    assert!(
        events.iter().any(|e| e.kind == EventType::ToolCallPending),
        "the pending event reaches the consumer as it is"
    );
    let resumed = snapshots.0.with(|w| w[parked_snapshots..].to_vec());
    // The first snapshot of the resume is taken before the wait is
    // released; none after it holds a wait.
    assert!(!resumed.is_empty());
    assert!(
        resumed[1..].iter().all(|&w| w == 0),
        "a snapshot holds a wait the reference never parked: {resumed:?}"
    );
}
