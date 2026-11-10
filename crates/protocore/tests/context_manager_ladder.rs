// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `SummariserLadder` (`session_compaction.py:951-998`): the first rung that
//! answers, each asked for its own model, the run's own provider last.

#[path = "ctx/mod.rs"]
mod ctx;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use protocore::contracts::types::{ContentBlock, Message, MessageRole, StopReason, TextBlock};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::llm::{LlmProvider, ProviderStream, Summariser};
use protocore::ports::{CallCx, PortError, PortFuture, native};
use protocore::runtime::context::session_compaction::{SummariserLadder, fixed_fallback};
use serde_json::{Map, Value};

/// What a scripted provider does when asked.
#[derive(Clone)]
enum Step {
    Say(&'static str),
    Raise(&'static [&'static str], &'static str),
    Hang,
}

/// A provider that answers `complete_text` from a script and records the
/// model of every request.
struct Scripted {
    step: Step,
    models: LevelLock<Vec<String>>,
    counted: AtomicUsize,
}

impl Scripted {
    fn new(step: Step) -> Arc<Self> {
        Arc::new(Self {
            step,
            models: LevelLock::new(Level::Cell, Vec::new()),
            counted: AtomicUsize::new(0),
        })
    }

    fn models(&self) -> Vec<String> {
        self.models.with(|models| models.clone())
    }
}

fn reply(text: &str) -> LLMResponse {
    LLMResponse {
        message: Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::Text(TextBlock::new(text))],
        ),
        stop_reason: StopReason::EndTurn,
        usage: Default::default(),
    }
}

impl LlmProvider for Scripted {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        unreachable!("not used")
    }

    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        native(async { Ok(reply("structured")) })
    }

    fn complete_text<'a>(&'a self, _: &CallCx, request: LLMRequest) -> PortFuture<'a, LLMResponse> {
        self.models.with(|models| models.push(request.model));
        let step = self.step.clone();
        native(async move {
            match step {
                Step::Say(text) => Ok(reply(text)),
                Step::Raise(classes, message) => {
                    Err(PortError::exception(classes.iter().copied(), message))
                }
                Step::Hang => std::future::pending().await,
            }
        })
    }

    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        self.counted.fetch_add(1, Ordering::SeqCst);
        Ok(text.len() as i64)
    }
}

const LLM_ERROR: &[&str] = &[
    "protocore.contracts.llm.LLMRateLimitError",
    "protocore.contracts.llm.LLMError",
    "builtins.Exception",
    "builtins.BaseException",
];
const VALUE_ERROR: &[&str] = &[
    "builtins.ValueError",
    "builtins.Exception",
    "builtins.BaseException",
];

fn rung(provider: &Arc<Scripted>, model: &str, label: &str) -> Summariser {
    Summariser {
        provider: provider.clone(),
        model: model.into(),
        label: label.into(),
    }
}

fn request() -> LLMRequest {
    LLMRequest::new(
        "run-model",
        vec![Message::text_message(MessageRole::User, "summarise")],
    )
}

fn text_of(response: &LLMResponse) -> String {
    response.message.text()
}

fn ladder(
    rungs: Vec<Summariser>,
    fallback: &Arc<Scripted>,
    per_call: Option<f64>,
) -> SummariserLadder {
    SummariserLadder::on_tokio(rungs, fixed_fallback(fallback.clone()), per_call)
}

#[tokio::test]
async fn the_first_rung_that_answers_wins_and_gets_its_own_model() {
    let cheap = Scripted::new(Step::Say("cheap"));
    let strong = Scripted::new(Step::Say("strong"));
    let own = Scripted::new(Step::Say("own"));
    let ladder = ladder(
        vec![rung(&cheap, "cheap-1", ""), rung(&strong, "strong-1", "")],
        &own,
        None,
    );
    let (cx, _guard) = ctx::harness::cx_with(own.clone(), ctx::harness::memory_blobs());

    let response = ladder.complete_text(&cx, request()).await.unwrap();

    assert_eq!(text_of(&response), "cheap");
    assert_eq!(cheap.models(), ["cheap-1"]);
    assert!(strong.models().is_empty() && own.models().is_empty());
}

#[tokio::test]
async fn a_rung_that_raises_an_llm_error_hands_over_to_the_next() {
    let cheap = Scripted::new(Step::Raise(LLM_ERROR, "slow down"));
    let strong = Scripted::new(Step::Say("strong"));
    let own = Scripted::new(Step::Say("own"));
    let ladder = ladder(
        vec![rung(&cheap, "cheap-1", ""), rung(&strong, "strong-1", "")],
        &own,
        None,
    );
    let (cx, _guard) = ctx::harness::cx_with(own.clone(), ctx::harness::memory_blobs());

    let response = ladder.complete_text(&cx, request()).await.unwrap();

    assert_eq!(text_of(&response), "strong");
    assert_eq!(cheap.models(), ["cheap-1"]);
    assert_eq!(strong.models(), ["strong-1"]);
    assert!(own.models().is_empty());
}

#[tokio::test]
async fn with_every_rung_failed_the_runs_own_provider_gets_the_request_as_built() {
    let cheap = Scripted::new(Step::Raise(LLM_ERROR, "no quota"));
    let own = Scripted::new(Step::Say("own"));
    let ladder = ladder(vec![rung(&cheap, "cheap-1", "")], &own, None);
    let (cx, _guard) = ctx::harness::cx_with(own.clone(), ctx::harness::memory_blobs());

    let response = ladder.complete_text(&cx, request()).await.unwrap();

    assert_eq!(text_of(&response), "own");
    assert_eq!(own.models(), ["run-model"]);
}

#[tokio::test]
async fn an_error_that_is_neither_llm_nor_timeout_ends_the_ladder() {
    let cheap = Scripted::new(Step::Raise(VALUE_ERROR, "bad"));
    let strong = Scripted::new(Step::Say("strong"));
    let own = Scripted::new(Step::Say("own"));
    let ladder = ladder(
        vec![rung(&cheap, "cheap-1", ""), rung(&strong, "strong-1", "")],
        &own,
        None,
    );
    let (cx, _guard) = ctx::harness::cx_with(own.clone(), ctx::harness::memory_blobs());

    let error = ladder.complete_text(&cx, request()).await.unwrap_err();

    assert!(error.is_instance("builtins.ValueError"), "{error}");
    assert!(strong.models().is_empty() && own.models().is_empty());
}

#[tokio::test]
async fn the_fallbacks_own_error_is_not_swallowed() {
    let own = Scripted::new(Step::Raise(LLM_ERROR, "down"));
    let ladder = ladder(Vec::new(), &own, None);
    let (cx, _guard) = ctx::harness::cx_with(own.clone(), ctx::harness::memory_blobs());

    let error = ladder.complete_text(&cx, request()).await.unwrap_err();

    assert!(
        error.is_instance("protocore.contracts.llm.LLMError"),
        "{error}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_rung_that_stalls_past_the_per_call_deadline_hands_over() {
    let stalled = Scripted::new(Step::Hang);
    let strong = Scripted::new(Step::Say("strong"));
    let own = Scripted::new(Step::Say("own"));
    let ladder = ladder(
        vec![rung(&stalled, "slow-1", ""), rung(&strong, "strong-1", "")],
        &own,
        Some(5.0),
    );
    let (cx, _guard) = ctx::harness::cx_with(own.clone(), ctx::harness::memory_blobs());

    let started = tokio::time::Instant::now();
    let response = ladder.complete_text(&cx, request()).await.unwrap();

    assert_eq!(text_of(&response), "strong");
    assert_eq!(started.elapsed(), Duration::from_secs(5));
    assert_eq!(stalled.models(), ["slow-1"]);
}

#[tokio::test(start_paused = true)]
async fn the_fallback_is_held_to_the_per_call_deadline_too() {
    let own = Scripted::new(Step::Hang);
    let ladder = ladder(Vec::new(), &own, Some(2.0));
    let (cx, _guard) = ctx::harness::cx_with(own.clone(), ctx::harness::memory_blobs());

    let error = ladder.complete_text(&cx, request()).await.unwrap_err();

    assert!(error.is_instance("builtins.TimeoutError"), "{error}");
}

#[tokio::test]
async fn the_deadline_of_the_whole_ladder_is_one_call_per_rung_and_the_fallback() {
    let own = Scripted::new(Step::Say("own"));
    let a = Scripted::new(Step::Say("a"));
    let ladder = ladder(vec![rung(&a, "a", ""), rung(&a, "b", "")], &own, Some(1.0));

    assert_eq!(ladder.deadline_for(10.0), 30.0);
    assert_eq!((ladder.deadline_fn())(4.0).unwrap(), 12.0);
    assert_eq!(ladder.per_call_timeout_seconds(), Some(1.0));
}

#[tokio::test]
async fn the_rung_is_named_by_its_label_else_its_model() {
    let a = Scripted::new(Step::Say("a"));
    assert_eq!(rung(&a, "m", "").name(), "m");
    assert_eq!(rung(&a, "m", "cheap").name(), "cheap");
}

#[tokio::test]
async fn everything_but_complete_text_goes_to_the_fallback() {
    let cheap = Scripted::new(Step::Say("cheap"));
    let own = Scripted::new(Step::Say("own"));
    let ladder = ladder(vec![rung(&cheap, "cheap-1", "")], &own, None);
    let (cx, _guard) = ctx::harness::cx_with(own.clone(), ctx::harness::memory_blobs());

    let structured = ladder
        .complete_structured(&cx, request(), Map::new())
        .await
        .unwrap();
    assert_eq!(text_of(&structured), "structured");
    assert_eq!(ladder.count_tokens(&cx, "abcd", None).unwrap(), 4);
    assert_eq!(own.counted.load(Ordering::SeqCst), 1);
    assert_eq!(cheap.counted.load(Ordering::SeqCst), 0);
}
