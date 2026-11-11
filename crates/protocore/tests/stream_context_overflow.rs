// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_handle_context_window_exceeded` (`query.py:5956`) on the native turn: a
//! rejection for length raises the estimate factor to the floor it proves,
//! a measured one is retried once with a smaller output cap, an unmeasured
//! one is compacted reactively, and a refusal of the local fit is the same
//! failure as the provider's.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness::{collect, rig_with, start};
use protocore::contracts::llm::{LLMRequest, LLMResponse, LlmError};
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, TextBlock, ToolResultBlock, ToolUseBlock,
};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::CallCx;
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::{PortError, PortFuture};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use protocore::runtime::turn_policies::llm_port_error;
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::{Value, json};

/// Refuses the first `refusals` requests for length, then answers as the
/// in-memory provider does; keeps every request.
struct Refuses {
    refusals: usize,
    sizes: (Option<i64>, Option<i64>, Option<i64>),
    seen: AtomicUsize,
    requests: LevelLock<Vec<LLMRequest>>,
    inner: InMemoryLLMProvider,
}

impl Refuses {
    fn new(refusals: usize, sizes: (Option<i64>, Option<i64>, Option<i64>)) -> Arc<Self> {
        Arc::new(Self {
            refusals,
            sizes,
            seen: AtomicUsize::new(0),
            requests: LevelLock::new(Level::Cell, Vec::new()),
            inner: InMemoryLLMProvider::new(),
        })
    }

    fn requests(&self) -> Vec<LLMRequest> {
        self.requests.with(|r| r.clone())
    }
}

impl LlmProvider for Refuses {
    fn stream_with_tools<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        self.requests.with(|r| r.push(request.clone()));
        if self.seen.fetch_add(1, Ordering::SeqCst) < self.refusals {
            let (window, input, requested) = self.sizes;
            return protocore::ports::ready(Err(llm_port_error(
                LlmError::context_window_exceeded("prompt too long", window, input, requested),
            )));
        }
        self.inner.stream_with_tools(cx, request)
    }
    fn complete_structured<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
        schema: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        self.inner.complete_structured(cx, request, schema)
    }
    fn complete_text<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        self.inner.complete_text(cx, request)
    }
    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok(InMemoryLLMProvider::count_tokens(text))
    }
}

fn engine(llm: Arc<Refuses>, window: i64) -> QueryEngine {
    engine_with(llm, window, json!({}))
}

/// The engine with `more` constants over the ones every test here sets.
fn engine_with(llm: Arc<Refuses>, window: i64, more: Value) -> QueryEngine {
    let base = rig_with(llm.clone(), InMemoryLLMProvider::new());
    let mut config = (*base.engine.config()).clone();
    let Value::Object(mut update) = json!({
        "model_context_window": window,
        "tool_result_stale_trim_enabled": false,
        "tool_result_split_enabled": false,
        "tool_result_image_keep": null,
        "exact_token_count_enabled": false,
    }) else {
        unreachable!()
    };
    if let Value::Object(more) = more {
        update.extend(more);
    }
    config.rc = Arc::new(config.rc.with_update(update).unwrap());
    let engine = QueryEngine::new(config, (*base.engine.ports()).clone()).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(base.snapshots.clone()),
        ..EngineSeams::default()
    });
    engine
}

fn read_rounds() -> Vec<Message> {
    rounds(2)
}

/// `count` rounds of a Read and its result, each result a few thousand tokens.
fn rounds(count: usize) -> Vec<Message> {
    let mut out = vec![Message::text_message(MessageRole::User, "Refactor main.py")];
    for round in 0..count {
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

async fn turn(engine: &QueryEngine, llm: &Refuses, text: &str) -> Vec<TurnEvent> {
    llm.inner.queue_response("done", StopReason::EndTurn, 1, 1);
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, text)))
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

#[tokio::test]
async fn a_measured_rejection_is_retried_once_with_a_smaller_cap() {
    let llm = Refuses::new(1, (Some(65_536), Some(60_000), Some(8_192)));
    let engine = engine(llm.clone(), 65_536);
    let events = turn(&engine, &llm, "hello").await;
    let sent = llm.requests();
    assert_eq!(sent.len(), 2, "{:?}", reasons(&events));
    assert!(
        reasons(&events)
            .iter()
            .any(|r| r == "context_overflow_corrective_retry")
    );
    // The provider said 4512 tokens of room are left, less the safety.
    let safe = 65_536 - 60_000 - engine.rc().request_context_safety_tokens;
    assert!(
        sent[1].max_tokens <= safe,
        "{} > {safe}",
        sent[1].max_tokens
    );
    assert!(sent[1].max_tokens < sent[0].max_tokens);
    // A quoted prompt size is the calibration floor.
    assert!(engine.rc().token_estimate_calibration > 1.0);
    assert_eq!(engine.state(), LoopState::Completed);
}

/// The cap of the retry is the ratio of the cap the rejected request was
/// fitted to, not of the cap the configuration asks for (the substitute of
/// `test_context_window_retry_ceiling_uses_the_fitted_wire_cap`). Five
/// rounds leave the fit a cap below what the ratio asks for, under the
/// routine trigger.
#[tokio::test]
async fn the_retry_cap_is_a_share_of_the_fitted_wire_cap() {
    let llm = Refuses::new(1, (None, None, None));
    let engine = engine_with(
        llm.clone(),
        20_000,
        json!({"compaction_trigger_ratio": 0.95, "compaction_trigger_turn_headroom_ratio": 0.0}),
    );
    engine.set_history(rounds(5).into());
    let events = turn(&engine, &llm, "go on").await;
    let sent = llm.requests();
    assert_eq!(sent.len(), 2, "{:?}", reasons(&events));
    let rc = engine.rc();
    let asked = (20_000.0 * rc.llm_output_max_tokens_ratio) as i64;
    let fitted = sent[0].max_tokens;
    assert!(
        fitted < asked,
        "the fit did not lower the cap: {fitted} >= {asked}"
    );
    assert_eq!(
        sent[1].max_tokens,
        (fitted as f64 * rc.context_overflow_retry_output_ratio) as i64
    );
    assert_eq!(engine.state(), LoopState::Completed);
}

#[tokio::test]
async fn an_unmeasured_rejection_is_compacted_reactively_then_retried() {
    let llm = Refuses::new(1, (None, None, None));
    let engine = engine(llm.clone(), 1_000_000);
    engine.set_history(read_rounds().into());
    let events = turn(&engine, &llm, "go on").await;
    let reasons = reasons(&events);
    let opened = reasons.iter().position(|r| r == "reactive_413").unwrap();
    let closed = reasons
        .iter()
        .position(|r| r == "reactive_413_compaction_completed")
        .unwrap();
    assert!(opened < closed, "{reasons:?}");
    let started: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EventType::CompactionStarted)
        .collect();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].payload["reason"], json!("reactive_413"));
    assert_eq!(llm.requests().len(), 2);
    assert_eq!(engine.state(), LoopState::Completed);
}

#[tokio::test]
async fn a_second_rejection_after_the_reactive_pass_ends_the_run() {
    let llm = Refuses::new(usize::MAX, (None, None, None));
    let engine = engine(llm.clone(), 1_000_000);
    engine.set_history(read_rounds().into());
    let events = turn(&engine, &llm, "go on").await;
    assert_eq!(engine.state(), LoopState::Failed);
    let errors: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EventType::Error)
        .map(|e| e.payload["kind"].clone())
        .collect();
    assert_eq!(errors.last(), Some(&json!("llm_context_window_exceeded")));
}

#[tokio::test]
async fn a_request_the_local_fit_refuses_is_compacted_once_and_never_sent() {
    let llm = Refuses::new(0, (None, None, None));
    // A window the message alone fills.
    let engine = engine(llm.clone(), 2_048);
    let events = turn(&engine, &llm, &"word ".repeat(4_000)).await;
    assert!(llm.requests().is_empty());
    assert_eq!(engine.state(), LoopState::Failed);
    // One reactive pass, then the run ends on the refusal.
    let passes = events
        .iter()
        .filter(|e| e.kind == EventType::CompactionStarted)
        .count();
    assert_eq!(passes, 1);
    // A local refusal is not provider evidence: the factor stays.
    assert_eq!(engine.rc().token_estimate_calibration, 1.0);
    assert!(
        events.iter().any(|e| e.kind == EventType::Error
            && e.payload["kind"] == json!("llm_context_window_exceeded"))
    );
}
