// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every tool call keeps an id of its own within the conversation
//! (`protocore.runtime.tool_call_ids`, the reference's
//! `tests/scenarios/test_repeated_tool_call_ids.py`): a provider that repeats
//! an id - across two responses, inside one, or one the host reserved - has
//! the repeat renamed as the response arrives, and a stored history with a
//! repeat is read back with both calls and both results.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, start};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, TextBlock, ToolDefinition, ToolResult,
    ToolResultBlock, ToolUseBlock,
};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::ToolContext;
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

const KIMI_ID: &str = "functions.Note:0";

/// `EchoTool(tool_name="Note")`: answers `noted <v>`.
struct Note {
    calls: Arc<LevelLock<Vec<Map<String, Value>>>>,
}

impl Tool for Note {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Note".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Note",
            "description": "Note tool",
            "parameters": {"type": "object", "properties": {"v": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        self.calls.with(|c| c.push(arguments.clone()));
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let v = arguments
            .get("v")
            .and_then(Value::as_str)
            .unwrap_or_default();
        ready(Ok(ToolResult::new(call_id, format!("noted {v}"))))
    }
}

type Calls = Arc<LevelLock<Vec<Map<String, Value>>>>;

fn engine(llm: &InMemoryLLMProvider) -> (QueryEngine, Calls, InMemoryEventStream) {
    let registry = Arc::new(ToolRegistry::new(LexiconChoice::Off, None));
    let events = InMemoryEventStream::new();
    let ports = Ports::new(
        Arc::new(llm.clone()),
        registry.clone(),
        Arc::new(events.clone()),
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
    let calls: Calls = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry
        .register(
            &cx,
            Arc::new(Note {
                calls: calls.clone(),
            }),
        )
        .unwrap();
    (engine, calls, events)
}

fn args(v: &str) -> Map<String, Value> {
    let Value::Object(m) = json!({"v": v}) else {
        unreachable!()
    };
    m
}

async fn run(
    engine: &QueryEngine,
    text: &str,
) -> Vec<protocore::runtime::events::envelope::TurnEvent> {
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, text)))
        .unwrap();
    let (mut pull, task) = start(engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    events
}

/// `(call id, value, result)` of every call of `messages`.
fn pairs(messages: &[Arc<Message>]) -> Vec<(String, String, String)> {
    let mut results: std::collections::HashMap<String, String> = Default::default();
    for message in messages {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult(r) = block {
                results
                    .entry(r.tool_call_id.clone())
                    .or_insert(r.content.clone());
            }
        }
    }
    messages
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolUse(u) => {
                let v: Value = serde_json::from_str(&u.arguments_json).unwrap();
                Some((
                    u.tool_call_id.clone(),
                    v["v"].as_str().unwrap_or_default().to_owned(),
                    results.get(&u.tool_call_id).cloned().unwrap_or_default(),
                ))
            }
            _ => None,
        })
        .collect()
}

fn every_call_kept_with_its_own_result(messages: &[Arc<Message>], values: &[&str]) {
    let pairs = pairs(messages);
    assert_eq!(
        pairs.iter().map(|p| p.1.as_str()).collect::<Vec<_>>(),
        values
    );
    let ids: std::collections::HashSet<&String> = pairs.iter().map(|p| &p.0).collect();
    assert_eq!(ids.len(), pairs.len(), "{pairs:?}");
    for (_, v, result) in &pairs {
        assert_eq!(result, &format!("noted {v}"));
    }
}

fn request(llm: &InMemoryLLMProvider, at: usize) -> Vec<Arc<Message>> {
    match &llm.calls()[at] {
        RecordedCall::Native(request) => request.messages.clone(),
        RecordedCall::Host(_) => panic!("a native request"),
    }
}

fn history_uses(engine: &QueryEngine) -> Vec<String> {
    engine
        .history()
        .iter()
        .flat_map(|m| m.content_blocks.clone())
        .filter_map(|b| match b {
            ContentBlock::ToolUse(u) => Some(u.tool_call_id),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_repeated_id_across_two_responses_keeps_both_calls() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_tool_call_response(KIMI_ID, "Note", Some(&args("a")), "", 0);
    llm.queue_tool_call_response(KIMI_ID, "Note", Some(&args("b")), "", 0);
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (engine, calls, _) = engine(&llm);
    let events = run(&engine, "take two notes").await;

    assert_eq!(calls.with(|c| c.clone()), vec![args("a"), args("b")]);
    every_call_kept_with_its_own_result(&request(&llm, 2), &["a", "b"]);
    let kept = history_uses(&engine);
    // The provider's own id is kept where it was unique; only the repeat is renamed,
    // in the provider's shape.
    assert_eq!(
        kept,
        vec![KIMI_ID.to_owned(), "functions.Note:1".to_owned()]
    );
    // The reader sees the ids the history keeps.
    for kind in [
        EventType::ToolUseStart,
        EventType::ToolUseStop,
        EventType::ToolResult,
    ] {
        let seen: Vec<String> = events
            .iter()
            .filter(|e| e.kind == kind)
            .map(|e| {
                e.payload["tool_call_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        assert_eq!(seen, kept, "{kind:?}");
    }
    // The engine remembers every id the conversation used.
    assert_eq!(
        engine.tool_call_ids_used(),
        vec![KIMI_ID.to_owned(), "functions.Note:1".to_owned()]
    );
}

#[tokio::test]
async fn a_repeated_id_inside_one_response_keeps_both_calls() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            (KIMI_ID.to_owned(), "Note".to_owned(), args("a")),
            (KIMI_ID.to_owned(), "Note".to_owned(), args("b")),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (engine, calls, _) = engine(&llm);
    run(&engine, "take two notes").await;

    let mut seen: Vec<String> = calls
        .with(|c| c.clone())
        .iter()
        .map(|a| a["v"].as_str().unwrap().to_owned())
        .collect();
    seen.sort();
    assert_eq!(seen, ["a", "b"]);
    every_call_kept_with_its_own_result(&request(&llm, 1), &["a", "b"]);
}

#[tokio::test]
async fn an_id_the_host_reserved_is_not_issued_again() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_tool_call_response(KIMI_ID, "Note", Some(&args("a")), "", 0);
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (engine, _, _) = engine(&llm);
    engine.reserve_tool_call_ids([KIMI_ID.to_owned()]);
    run(&engine, "take a note").await;
    assert_eq!(history_uses(&engine), vec!["functions.Note:1".to_owned()]);
}

fn stored(id: &str, value: &str) -> [Message; 2] {
    [
        Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: id.into(),
                name: "Note".into(),
                arguments_json: json!({"v": value}).to_string(),
            })],
        ),
        Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new(
                id,
                format!("noted {value}"),
            ))],
        ),
    ]
}

#[tokio::test]
async fn a_stored_history_with_a_repeated_id_loses_nothing() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (engine, _, _) = engine(&llm);
    let mut history = vec![Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new("take two notes"))],
    )];
    history.extend(stored(KIMI_ID, "a"));
    history.extend(stored(KIMI_ID, "b"));
    engine.set_history(history.into());
    run(&engine, "and now?").await;
    every_call_kept_with_its_own_result(&request(&llm, 0), &["a", "b"]);
}
