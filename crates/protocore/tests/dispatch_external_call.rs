// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A call whose executor went away is parked, and handed over again when the
//! executor is back (the reference's `tests/scenarios/test_external_call_pause.py`):
//! the tool raises `ExternalCallPauseRequested`, the dispatcher announces it
//! with a `tool_call_pending` tagged `external_call`, the loop parks it as an
//! `external_call` interrupt with nothing written for it and its intent
//! `PAUSED_EXTERNAL`, and `redispatch_external_calls` dispatches the same
//! call again past the gate; a call still away parks again under the same
//! identity.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use harness::collect;
use protocore::contracts::interrupt::InterruptKind;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, ToolDefinition, ToolResult,
};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, Raised, ready};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::intent;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_dispatch::{EXTERNAL_CALL_PAUSE_CLASS, RaisedReader};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

/// The reader a host installs: here the payload rides as the message's JSON.
struct JsonPayload;

impl RaisedReader for JsonPayload {
    fn structured_error(&self, _: &Raised) -> Option<Map<String, Value>> {
        None
    }
    fn ask_user_payload(&self, _: &Raised) -> Result<Option<Map<String, Value>>, PortError> {
        Ok(None)
    }
    fn external_call_payload(
        &self,
        raised: &Raised,
    ) -> Result<Option<Map<String, Value>>, PortError> {
        Ok(serde_json::from_str(raised.message()).ok())
    }
}

/// A command run on a machine the run does not own: away until `back`.
struct Remote {
    back: Arc<AtomicBool>,
    invoked: Arc<AtomicUsize>,
}

impl Tool for Remote {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Remote".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Remote",
            "description": "Remote tool",
            "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        _arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        self.invoked.fetch_add(1, Ordering::SeqCst);
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if !self.back.load(Ordering::SeqCst) {
            return ready(Err(PortError::exception(
                [EXTERNAL_CALL_PAUSE_CLASS, "builtins.Exception"],
                json!({"machine": "box-1"}).to_string(),
            )));
        }
        ready(Ok(ToolResult::new(call_id, "ran on box-1")))
    }
}

struct Rig {
    engine: QueryEngine,
    llm: InMemoryLLMProvider,
    back: Arc<AtomicBool>,
    invoked: Arc<AtomicUsize>,
}

fn rig() -> Rig {
    protocore::runtime::tool_dispatch::install_raised_reader(Arc::new(JsonPayload));
    let llm = InMemoryLLMProvider::new();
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
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let back = Arc::new(AtomicBool::new(false));
    let invoked = Arc::new(AtomicUsize::new(0));
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry
        .register(
            &cx,
            Arc::new(Remote {
                back: back.clone(),
                invoked: invoked.clone(),
            }),
        )
        .unwrap();
    Rig {
        engine,
        llm,
        back,
        invoked,
    }
}

fn cmd() -> Map<String, Value> {
    let Value::Object(m) = json!({"cmd": "make"}) else {
        unreachable!()
    };
    m
}

fn results(engine: &QueryEngine) -> Vec<(String, String)> {
    engine
        .history()
        .iter()
        .flat_map(|m| m.content_blocks.clone())
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => Some((r.tool_call_id, r.content)),
            _ => None,
        })
        .collect()
}

async fn redispatch(engine: &QueryEngine) -> Vec<TurnEvent> {
    let (drive, mut pull) = NativeDrive::open();
    let mut cx = engine.call_cx(drive, DriveId::next());
    let events = tokio::spawn(async move { collect(&mut pull).await });
    protocore::runtime::query::resume::redispatch_external_calls(engine, &mut cx)
        .await
        .unwrap();
    drop(cx);
    events.await.unwrap()
}

async fn park(rig: &Rig) -> Vec<TurnEvent> {
    rig.llm
        .queue_tool_call_response("call-1", "Remote", Some(&cmd()), "", 0);
    let admitted = rig
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "build it")))
        .unwrap();
    let (mut pull, task) = harness::start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    events
}

#[tokio::test]
async fn a_call_whose_executor_went_away_is_parked_not_failed() {
    let rig = rig();
    let events = park(&rig).await;

    assert_eq!(rig.engine.state(), LoopState::Awaiting);
    let waits = rig.engine.pending_interrupts();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].kind, InterruptKind::ExternalCall);
    assert_eq!(waits[0].tool_call_id, "call-1");
    assert_eq!(
        Value::Object(waits[0].payload.clone()),
        json!({"machine": "box-1"})
    );
    let pending = events
        .iter()
        .find(|e| e.kind == EventType::ToolCallPending)
        .expect("a tool_call_pending event");
    assert_eq!(pending.payload["kind"], json!("external_call"));
    assert_eq!(pending.payload["requires_approval"], json!(false));
    assert_eq!(
        pending.payload["external_call_payload"],
        json!({"machine": "box-1"})
    );
    // Nothing is written for a call that may still be running over there.
    assert!(results(&rig.engine).is_empty());
    let states: Vec<String> = rig
        .engine
        .with_state_host(|s| s.open_intents.iter().map(|i| i.state.clone()).collect());
    assert_eq!(states, vec![intent::PAUSED_EXTERNAL.to_owned()]);
}

#[tokio::test]
async fn a_call_handed_over_again_lands_its_result_once_the_executor_is_back() {
    let rig = rig();
    park(&rig).await;
    let parked = rig.engine.pending_interrupts()[0].clone();

    // Still away: parked again under the identity the host already holds.
    let events = redispatch(&rig.engine).await;
    assert_eq!(rig.engine.state(), LoopState::Awaiting);
    let again = rig.engine.pending_interrupts();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].interrupt_id, parked.interrupt_id);
    assert!(events.iter().any(|e| e.kind == EventType::InterruptParked));
    assert!(results(&rig.engine).is_empty());

    // Back: the same call runs through the dispatch and its result lands.
    rig.back.store(true, Ordering::SeqCst);
    redispatch(&rig.engine).await;
    assert_eq!(rig.engine.state(), LoopState::Running);
    assert!(rig.engine.pending_interrupts().is_empty());
    assert_eq!(
        results(&rig.engine),
        vec![("call-1".to_owned(), "ran on box-1".to_owned())]
    );
    assert_eq!(rig.invoked.load(Ordering::SeqCst), 3);
    assert!(rig.engine.with_state_host(|s| s.open_intents.is_empty()));

    // Nothing left parked: a further hand-over does nothing.
    let events = redispatch(&rig.engine).await;
    assert!(events.is_empty());
    assert_eq!(rig.invoked.load(Ordering::SeqCst), 3);

    // The next turn reads the result as the newest thing in the history.
    rig.llm.queue_response("built", StopReason::EndTurn, 1, 1);
    let admitted = rig.engine.admit(None).unwrap();
    let (mut pull, task) = harness::start(&rig.engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(rig.engine.state(), LoopState::Completed);
}

#[tokio::test]
async fn an_abandoned_external_call_is_closed_with_the_unknown_outcome() {
    use indexmap::IndexMap;
    use protocore::contracts::interrupt::{InterruptDecision, InterruptResolution};
    let rig = rig();
    park(&rig).await;
    let parked = rig.engine.pending_interrupts()[0].clone();
    let mut resolutions = IndexMap::new();
    resolutions.insert(
        parked.interrupt_id.clone(),
        InterruptResolution::new(parked.interrupt_id.clone(), InterruptDecision::Abandon),
    );
    rig.llm.queue_response("noted", StopReason::EndTurn, 1, 1);
    let (drive, mut pull) = NativeDrive::open();
    let mut cx = rig.engine.call_cx(drive, DriveId::next());
    let events = tokio::spawn(async move { collect(&mut pull).await });
    protocore::runtime::query::resume::resume_interrupts(&rig.engine, &mut cx, &resolutions, false)
        .await
        .unwrap();
    drop(cx);
    events.await.unwrap();
    let rc = rig.engine.rc();
    // Not "never approved, nothing changed": the command may have run.
    assert_eq!(
        results(&rig.engine),
        vec![(
            "call-1".to_owned(),
            rc.tool_result_unknown_outcome_placeholder.clone()
        )]
    );
    assert_ne!(
        rc.tool_result_unknown_outcome_placeholder,
        rc.tool_result_approval_abandoned_placeholder
    );
    assert!(rig.engine.with_state_host(|s| s.open_intents.is_empty()));
}

#[tokio::test]
async fn a_parked_call_missing_from_the_history_is_refused_before_anything_moves() {
    let rig = rig();
    park(&rig).await;
    // A second wait naming a call the history does not hold.
    protocore::runtime::query::dispatch::mark_awaiting_external_call(
        &rig.engine,
        "call-ghost",
        "Remote",
        Map::new(),
    )
    .unwrap();
    rig.back.store(true, Ordering::SeqCst);
    let (drive, mut pull) = NativeDrive::open();
    let mut cx = rig.engine.call_cx(drive, DriveId::next());
    let events = tokio::spawn(async move { collect(&mut pull).await });
    let refused =
        protocore::runtime::query::resume::redispatch_external_calls(&rig.engine, &mut cx).await;
    drop(cx);
    events.await.unwrap();
    assert!(refused.is_err());
    assert_eq!(rig.engine.state(), LoopState::Awaiting);
    assert_eq!(rig.engine.pending_interrupts().len(), 2);
    assert!(results(&rig.engine).is_empty(), "nothing was handed over");
    assert_eq!(rig.invoked.load(Ordering::SeqCst), 1);
}
