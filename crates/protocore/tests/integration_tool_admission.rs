// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One admission of tool calls, asked by every entry into dispatch: the
//! calls of a message that the per-message limit or the run's budget does
//! not allow are answered as not run, in the order the model asked, and not
//! charged to the tool-error count; a message the output cap cut is held to
//! the same admission, and one that was fanning out closes as an ordinary
//! message instead of being resumed.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness::{collect, start};
use protocore::contracts::llm::LLMStreamEvent;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{ContentBlock, Message, MessageRole, ToolDefinition, ToolResult};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::query::dispatch::RoundState;
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

struct Note(AtomicUsize);

impl Tool for Note {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Note".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Note",
            "description": "record a note",
            "parameters": {"type": "object", "properties": {"v": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        ready(Ok(ToolResult::new(call_id, "noted")))
    }
}

struct Run {
    engine: QueryEngine,
    llm: InMemoryLLMProvider,
    note: Arc<Note>,
}

fn run_with(rc: LoopConstants) -> Run {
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
    config.rc = Arc::new(LoopConstants {
        model_context_window: 100_000,
        tool_result_stale_trim_enabled: false,
        tool_result_split_enabled: false,
        tool_result_image_keep: None,
        ..rc
    });
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    let note = Arc::new(Note(AtomicUsize::new(0)));
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry.register(&cx, note.clone()).unwrap();
    Run { engine, llm, note }
}

fn event(name: &str, payload: Value) -> LLMStreamEvent {
    let Value::Object(payload) = payload else {
        unreachable!("a json! object")
    };
    LLMStreamEvent {
        name: name.to_owned(),
        payload,
    }
}

/// One assistant message of `count` whole `Note` calls, and a cut one when
/// `cut`; `stop` is how it ends.
fn fan_out(prefix: &str, count: usize, cut: Option<&str>, stop: &str) -> Vec<LLMStreamEvent> {
    let mut stream = vec![event("message_start", json!({}))];
    let calls = (0..count)
        .map(|i| (format!("{prefix}-{i}"), false))
        .chain(cut.map(|id| (id.to_owned(), true)));
    for (id, truncated) in calls {
        stream.push(event(
            "tool_use_start",
            json!({"tool_call_id": id, "tool_name": "Note"}),
        ));
        stream.push(event(
            "tool_use_stop",
            json!({
                "tool_call_id": id,
                "final_input": {"v": "x"},
                "truncated_by_output_cap": truncated && stop == "length",
                "args_partial_truncated": truncated,
            }),
        ));
    }
    stream.push(event("message_stop", json!({"stop_reason": stop})));
    stream
}

async fn run(r: &Run) -> Vec<TurnEvent> {
    let admitted = r
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "note")))
        .unwrap();
    let (mut pull, task) = start(&r.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    events
}

/// The results in the history, by call id: `(id, is_error, text)`.
fn results(engine: &QueryEngine) -> Vec<(String, bool, String)> {
    engine
        .history()
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => {
                Some((r.tool_call_id.clone(), r.is_error, r.content.clone()))
            }
            _ => None,
        })
        .collect()
}

fn error_kinds(events: &[TurnEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter(|e| e.kind == EventType::ToolResult && e.payload["is_error"] == json!(true))
        .map(|e| {
            (
                e.payload["tool_call_id"].as_str().unwrap().to_owned(),
                e.payload["error"]["kind"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect()
}

/// The stream is read to its end: what the admission does with a whole
/// message is what these tests ask (the cut that stops the read is
/// `a_fan_out_past_the_limit_is_cut_where_the_admission_refuses_the_first_call`).
fn limit(per_message: i64) -> LoopConstants {
    LoopConstants {
        max_tool_calls_per_turn: per_message,
        stream_tool_call_cut_enabled: false,
        ..LoopConstants::default()
    }
}

#[tokio::test]
async fn a_length_cut_fan_out_obeys_the_per_message_limit_and_closes_as_a_message() {
    let r = run_with(limit(4));
    r.llm
        .queue_scripted_stream(fan_out("n", 30, Some("n-cut"), "length"));
    r.llm.queue_response(
        "done",
        protocore::contracts::types::StopReason::EndTurn,
        1,
        1,
    );
    let events = run(&r).await;

    assert_eq!(r.note.0.load(Ordering::SeqCst), 4, "only the limit ran");
    let results = results(&r.engine);
    assert_eq!(results.len(), 31, "every call is answered: {results:?}");
    assert_eq!(
        results[4].2,
        "Not run: per-message tool call limit (4) reached."
    );
    let kinds = error_kinds(&events);
    assert!(
        kinds
            .iter()
            .filter(|(id, _)| id != "n-cut")
            .all(|(_, kind)| kind == "tool_call_cap")
    );
    assert!(kinds.contains(&("n-cut".to_owned(), "tool_call_truncated".to_owned())));
    // The cap cut it, a policy closed it as an ordinary message that made
    // tool calls, and the next message was the answer: no resume prompt, no
    // second stream of the fan-out.
    assert_eq!(r.llm.call_count(), 2);
    let stops: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EventType::MessageStop)
        .map(|e| e.payload["stop_reason"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(stops, ["tool_use", "end_turn"]);
}

#[tokio::test]
async fn a_batch_is_trimmed_to_what_the_run_budget_has_left() {
    let r = run_with(LoopConstants {
        leader_tool_call_soft_cap: 2,
        ..limit(24)
    });
    r.llm
        .queue_scripted_stream(fan_out("b", 6, None, "tool_use"));
    r.llm.queue_response(
        "done",
        protocore::contracts::types::StopReason::EndTurn,
        1,
        1,
    );
    r.llm.queue_response(
        "done",
        protocore::contracts::types::StopReason::EndTurn,
        1,
        1,
    );
    let events = run(&r).await;

    assert_eq!(r.note.0.load(Ordering::SeqCst), 2, "the budget left ran");
    let results = results(&r.engine);
    let refused: Vec<_> = results.iter().filter(|(_, error, _)| *error).collect();
    assert_eq!(refused.len(), 4);
    assert!(
        refused
            .iter()
            .all(|(_, _, text)| text == "Not run: tool-call budget for this run is spent.")
    );
    assert!(
        error_kinds(&events)
            .iter()
            .all(|(_, kind)| kind == "tool_call_cap")
    );
    // The refusals are not tool errors: the breaker and the streak are
    // left as they were.
    assert!(snapshot_of(&r.engine)["circuit_breaker_streak"].is_null());
}

fn snapshot_of(engine: &QueryEngine) -> Map<String, Value> {
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    snapshot_with(&cx, engine).unwrap()
}

#[tokio::test]
async fn the_message_count_travels_in_the_snapshot_and_is_restored() {
    let r = run_with(limit(3));
    r.engine.slots().with_unwitnessed(|round: &mut RoundState| {
        round.message_calls_admitted = 3;
        round.message_calls_carried = true;
    });
    let snapshot = snapshot_of(&r.engine);
    assert_eq!(snapshot["message_calls_admitted"], json!(3));
    assert_eq!(snapshot["message_calls_carried"], json!(true));

    let restored = run_with(limit(3));
    let (drive, _pull) = NativeDrive::open();
    let cx = restored.engine.call_cx(drive, DriveId::next());
    resume_from_snapshot(&restored.engine, &cx, &snapshot)
        .await
        .unwrap();
    let (admitted, carried) = restored
        .engine
        .slots()
        .with_unwitnessed(|round: &mut RoundState| {
            (round.message_calls_admitted, round.message_calls_carried)
        });
    assert_eq!((admitted, carried), (3, true));
}

#[tokio::test]
async fn a_message_that_asks_for_a_cut_call_again_spends_what_is_left_of_its_limit() {
    // Three calls and a cut one under an ordinary finish: the message that
    // asks for the cut call again is the same fan-out, so of its three whole
    // calls only the first (the call the cut left unrun, owed once) runs.
    let r = run_with(limit(3));
    r.llm
        .queue_scripted_stream(fan_out("a", 3, Some("a-cut"), "end_turn"));
    r.llm
        .queue_scripted_stream(fan_out("b", 3, None, "tool_use"));
    r.llm.queue_response(
        "done",
        protocore::contracts::types::StopReason::EndTurn,
        1,
        1,
    );
    run(&r).await;
    assert_eq!(r.note.0.load(Ordering::SeqCst), 3 + 1);
    let refused = results(&r.engine)
        .into_iter()
        .filter(|(id, error, _)| id.starts_with("b-") && *error)
        .count();
    assert_eq!(refused, 2);
}

#[tokio::test]
async fn a_fan_out_past_the_limit_is_cut_where_the_admission_refuses_the_first_call() {
    let r = run_with(LoopConstants {
        stream_tool_call_cut_enabled: true,
        ..limit(4)
    });
    r.llm
        .queue_scripted_stream(fan_out("n", 30, None, "tool_use"));
    r.llm.queue_response(
        "done",
        protocore::contracts::types::StopReason::EndTurn,
        1,
        1,
    );
    let events = run(&r).await;

    // The calls the admission runs, and the first one past them, which tells
    // the model why; the calls after it were never read.
    assert_eq!(r.note.0.load(Ordering::SeqCst), 4);
    let results = results(&r.engine);
    assert_eq!(results.len(), 5, "{results:?}");
    assert_eq!(
        results[4].2,
        "Not run: per-message tool call limit (4) reached."
    );
    let cuts: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EventType::ToolCallStreamCut)
        .map(|e| e.payload.clone())
        .collect();
    assert_eq!(cuts.len(), 1);
    assert_eq!(
        (
            cuts[0]["kept"].as_i64(),
            cuts[0]["room"].as_i64(),
            cuts[0]["refused"].as_i64()
        ),
        (Some(5), Some(4), Some(1))
    );
    assert_eq!(r.llm.call_count(), 2);
    let stops: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EventType::MessageStop)
        .map(|e| e.payload.clone())
        .collect();
    assert_eq!(stops[0]["stop_reason"], "tool_use");
    assert_eq!(stops[0]["stream_cut"], true);
    assert_eq!(stops[1]["stop_reason"], "end_turn");
    assert!(stops[1].get("stream_cut").is_none());
}

#[tokio::test]
async fn a_limit_as_large_as_a_count_can_be_runs_the_message_whole() {
    // `max_tool_calls_per_turn` has no upper bound: the room of the message is
    // the limit itself, and the room and one more is not counted past it.
    let r = run_with(LoopConstants {
        stream_tool_call_cut_enabled: true,
        ..limit(i64::MAX)
    });
    r.llm
        .queue_scripted_stream(fan_out("n", 3, None, "tool_use"));
    r.llm.queue_response(
        "done",
        protocore::contracts::types::StopReason::EndTurn,
        1,
        1,
    );
    let events = run(&r).await;

    assert_eq!(r.note.0.load(Ordering::SeqCst), 3);
    assert_eq!(results(&r.engine).len(), 3);
    assert!(
        !events
            .iter()
            .any(|e| e.kind == EventType::ToolCallStreamCut)
    );
}
