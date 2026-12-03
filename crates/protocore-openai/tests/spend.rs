// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The spend admission, the observers, the price table and the image loader
//! of the provider, as the reference runs them: what is called, in which
//! order, with what, and what an `Exception` or a cancellation of a callback
//! does to the call. The callbacks here are Rust closures; the same scenarios
//! with Python callbacks are in the binding's tests.

pub mod support;

use std::sync::Arc;
use std::time::Duration;

use protocore::contracts::llm::{
    LLMRequest, LlmErrorKind, ProviderDeltaKind, ProviderFailureReason, StreamCutNotice,
};
use protocore::contracts::types::{ImageRefBlock, Message, MessageRole};
use protocore::exec::cancel::{CancelSignal, cancellable_task};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::CallCx;
use protocore::ports::llm::{LlmProvider, StreamItem};
use protocore::ports::{PortError, PortFuture, native, ready};
use protocore::providers::spend::{
    ModelPricing, SpendEnd, SpendEstimate, SpendRefused, SpendSettlement,
};
use protocore_openai::provider::{
    CallbackFuture, FailureObservation, FailureObserver, Price, PricingLookup, ProviderOptions,
    ReserveError, SpendAdmission, UsageObservation, UsageObserver, llm_error_of,
};
use protocore_openai::spec::ImageLimits;
use protocore_openai::{EndpointSpec, Host, OpenAiCompatProvider};
use serde_json::{Value, json};
use support::cx::cx_with;
use support::{End, FakeServer, Reply};

type Log = Arc<LevelLock<Vec<String>>>;

fn log() -> Log {
    Arc::new(LevelLock::new(Level::Cell, Vec::new()))
}

fn events(log: &Log) -> Vec<String> {
    log.with(|events| events.clone())
}

fn note(log: &Log, event: impl Into<String>) {
    let event = event.into();
    log.with(|events| events.push(event));
}

fn exception(class: &str, message: &str) -> PortError {
    PortError::exception(
        [class, "builtins.Exception", "builtins.BaseException"],
        message,
    )
}

/// What a scripted admission does at each of its three calls.
#[derive(Clone)]
enum Verdict {
    Reserve(&'static str),
    Skip,
    Refuse(&'static str, Option<f64>),
    Raise(&'static str),
    Cancel,
    /// Never answers: the call stays inside the callback.
    Hang,
}

struct Admission {
    log: Log,
    reserve: Verdict,
    settle: Verdict,
    release: Verdict,
    seen: Arc<LevelLock<Vec<(String, Value)>>>,
}

impl Admission {
    fn new(log: &Log) -> Self {
        Self {
            log: log.clone(),
            reserve: Verdict::Reserve("res-1"),
            settle: Verdict::Skip,
            release: Verdict::Skip,
            seen: Arc::new(LevelLock::new(Level::Cell, Vec::new())),
        }
    }

    fn of(self) -> Arc<dyn SpendAdmission> {
        Arc::new(self)
    }
}

fn acted(verdict: Verdict) -> PortFuture<'static, ()> {
    native(async move {
        match verdict {
            Verdict::Raise(message) => Err(exception("builtins.RuntimeError", message)),
            Verdict::Cancel => Err(PortError::cancelled()),
            Verdict::Hang => std::future::pending().await,
            _ => Ok(()),
        }
    })
}

impl SpendAdmission for Admission {
    fn reserve(
        &self,
        _host: Host,
        estimate: SpendEstimate,
    ) -> CallbackFuture<'static, Option<String>, ReserveError> {
        note(
            &self.log,
            format!(
                "reserve {} {} prompt={} max={} cost={:?}",
                estimate.model,
                estimate.purpose,
                estimate.prompt_tokens,
                estimate.max_output_tokens,
                estimate.cost_usd
            ),
        );
        let verdict = self.reserve.clone();
        native_reserve(verdict)
    }

    fn settle(
        &self,
        _host: Host,
        reservation: String,
        settlement: SpendSettlement,
    ) -> PortFuture<'static, ()> {
        note(
            &self.log,
            format!(
                "settle {reservation} complete={} cost={:?}",
                settlement.complete, settlement.cost_usd
            ),
        );
        self.seen.with(|seen| {
            seen.push((
                "settle".into(),
                json!({
                    "usage": settlement.usage,
                    "raw": settlement.raw,
                    "complete": settlement.complete,
                    "estimated": settlement.estimated,
                    "finish_reason": settlement.finish_reason,
                }),
            ))
        });
        acted(self.settle.clone())
    }

    fn release(
        &self,
        _host: Host,
        reservation: String,
        outcome: SpendEnd,
        detail: String,
    ) -> PortFuture<'static, ()> {
        note(
            &self.log,
            format!("release {reservation} {outcome:?} ({detail})"),
        );
        acted(self.release.clone())
    }
}

fn native_reserve(verdict: Verdict) -> CallbackFuture<'static, Option<String>, ReserveError> {
    protocore_openai::host::callback(async move {
        match verdict {
            Verdict::Reserve(id) => Ok(Some(id.to_owned())),
            Verdict::Skip => Ok(None),
            Verdict::Refuse(message, after) => {
                Err(ReserveError::Refused(SpendRefused::new(message, after)))
            }
            Verdict::Raise(message) => Err(ReserveError::Failed(exception(
                "builtins.RuntimeError",
                message,
            ))),
            Verdict::Cancel => Err(ReserveError::Failed(PortError::cancelled())),
            Verdict::Hang => std::future::pending().await,
        }
    })
}

fn spec(server: &FakeServer) -> EndpointSpec {
    let mut spec = EndpointSpec::new("fake", server.base_url());
    spec.timeout_seconds = 5.0;
    spec.connect_timeout_seconds = 2.0;
    spec
}

fn request() -> LLMRequest {
    LLMRequest::new(
        "m-1",
        vec![Message::text_message(MessageRole::User, "hello")],
    )
}

fn built(server: &FakeServer, options: ProviderOptions) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(spec(server), options).expect("provider")
}

fn cx_of(provider: &OpenAiCompatProvider) -> (CallCx, Box<dyn std::any::Any>) {
    cx_with(Arc::new(provider.clone()), support::cx::memory_blobs())
}

fn chunk(delta: Value, finish: Option<&str>) -> String {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}).to_string()
}

fn usage_chunk(prompt: i64, completion: i64) -> String {
    json!({"choices": [], "usage": {"prompt_tokens": prompt, "completion_tokens": completion}})
        .to_string()
}

fn answer_reply() -> Reply {
    Reply::json(
        200,
        r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":10,"completion_tokens":2}}"#,
    )
}

fn stream_reply() -> Reply {
    Reply::sse(&[
        &chunk(json!({"content": "he"}), None),
        &chunk(json!({"content": "llo"}), Some("stop")),
        &usage_chunk(7, 3),
    ])
}

/// Read a stream to its end; the error that ended it, if any.
async fn read_all(
    provider: &OpenAiCompatProvider,
    cx: &CallCx,
) -> (Vec<ProviderDeltaKind>, Option<PortError>) {
    let mut stream = provider
        .stream_with_tools(cx, request())
        .await
        .expect("a stream");
    let mut kinds = Vec::new();
    let outcome = loop {
        match stream.next(cx).await {
            Ok(Some(StreamItem::Delta(delta))) => kinds.push(delta.kind),
            Ok(Some(StreamItem::Event(_))) => unreachable!(),
            Ok(None) => break None,
            Err(error) => break Some(error),
        }
    };
    let _ = stream.aclose(cx).await;
    (kinds, outcome)
}

fn usage_observer(log: &Log, raise: Option<&'static str>) -> UsageObserver {
    let log = log.clone();
    Arc::new(move |_host, seen: UsageObservation| {
        note(
            &log,
            format!(
                "usage {} {} {} in={} out={}",
                seen.endpoint,
                seen.model,
                seen.purpose.as_str(),
                seen.normalized["input_tokens"],
                seen.normalized["output_tokens"]
            ),
        );
        let raise = raise;
        native(async move {
            match raise {
                Some("cancel") => Err(PortError::cancelled()),
                Some("hang") => std::future::pending().await,
                Some(message) => Err(exception("builtins.RuntimeError", message)),
                None => Ok(()),
            }
        })
    })
}

fn failure_observer(
    log: &Log,
    raise: Option<&'static str>,
    seen: Arc<LevelLock<Vec<FailureObservation>>>,
) -> FailureObserver {
    let log = log.clone();
    Arc::new(move |_host, observation: FailureObservation| {
        note(&log, format!("failure {}", observation.status));
        seen.with(|all| all.push(observation));
        let raise = raise;
        native(async move {
            match raise {
                Some("cancel") => Err(PortError::cancelled()),
                Some(message) => Err(exception("builtins.RuntimeError", message)),
                None => Ok(()),
            }
        })
    })
}

// reserve, settle, release ---------------------------------------------------

#[tokio::test]
async fn a_streamed_call_reserves_observes_then_settles_and_never_releases() {
    let server = FakeServer::start(vec![stream_reply()]).await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            on_usage: Some(usage_observer(&log, None)),
            ..ProviderOptions::default()
        },
    );
    let (cx, _guard) = cx_of(&provider);
    let (kinds, error) = read_all(&provider, &cx).await;
    assert!(error.is_none());
    assert_eq!(kinds.last(), Some(&ProviderDeltaKind::Finish));
    assert_eq!(
        events(&log),
        [
            "reserve m-1 stream prompt=12 max=4096 cost=None",
            "usage fake m-1 stream in=7 out=3",
            "settle res-1 complete=true cost=None",
        ]
    );
}

#[tokio::test]
async fn settle_runs_before_the_usage_delta_is_yielded() {
    // The loop may stop reading at `finish`, so the settlement must already
    // be booked when `usage` reaches it.
    let server = FakeServer::start(vec![stream_reply()]).await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            ..ProviderOptions::default()
        },
    );
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    loop {
        match stream.next(&cx).await.expect("an item") {
            Some(StreamItem::Delta(d)) if d.kind == ProviderDeltaKind::Usage => break,
            Some(_) => {}
            None => panic!("no usage"),
        }
    }
    assert!(
        events(&log).iter().any(|e| e.starts_with("settle res-1")),
        "settled by the time usage is yielded: {:?}",
        events(&log)
    );
    drop(stream);
    assert!(!events(&log).iter().any(|e| e.starts_with("release")));
}

#[tokio::test]
async fn a_plain_call_settles_with_the_usage_and_does_not_release() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let log = log();
    let admission = Admission::new(&log);
    let seen = admission.seen.clone();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(admission.of()),
            on_usage: Some(usage_observer(&log, None)),
            ..ProviderOptions::default()
        },
    );
    provider
        .complete_text_async(&request())
        .await
        .expect("an answer");
    assert_eq!(
        events(&log),
        [
            "reserve m-1 text prompt=12 max=4096 cost=None",
            "usage fake m-1 text in=10 out=2",
            "settle res-1 complete=true cost=None",
        ]
    );
    let booked = seen.with(|all| all.clone());
    assert_eq!(booked[0].1["usage"]["input_tokens"], 10);
    assert_eq!(booked[0].1["raw"]["completion_tokens"], 2);
}

#[tokio::test]
async fn a_reply_with_no_counts_settles_as_incomplete() {
    let server = FakeServer::start(vec![Reply::json(
        200,
        r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#,
    )])
    .await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            ..ProviderOptions::default()
        },
    );
    provider
        .complete_text_async(&request())
        .await
        .expect("an answer");
    assert_eq!(events(&log)[1], "settle res-1 complete=false cost=None");
}

#[tokio::test]
async fn a_refusal_releases_as_refused_after_the_failure_observer_heard_it() {
    let server = FakeServer::start(vec![Reply::json_with(
        429,
        &[("Retry-After", "7"), ("Set-Cookie", "secret")],
        r#"{"error":{"message":"slow down"}}"#,
    )])
    .await;
    let log = log();
    let seen = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            on_failure: Some(failure_observer(&log, None, seen.clone())),
            ..ProviderOptions::default()
        },
    );
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("a refusal");
    assert_eq!(error.llm().expect("llm").kind, LlmErrorKind::RateLimit);
    assert_eq!(
        events(&log),
        [
            "reserve m-1 text prompt=12 max=4096 cost=None",
            "failure 429",
            "release res-1 Refused (the server refused the request)",
        ]
    );
    let observation = seen.with(|all| all[0].clone());
    assert_eq!(observation.endpoint, "fake");
    assert_eq!(observation.model, "m-1");
    assert_eq!(observation.status, 429);
    assert!(observation.body.contains("slow down"));
    // Only the headers that say when to retry are kept.
    assert_eq!(
        observation
            .headers
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["retry-after"]
    );
    assert_eq!(
        observation.failure.expect("a verdict").reason,
        ProviderFailureReason::RateLimit
    );
}

#[tokio::test]
async fn an_error_in_the_middle_of_a_stream_releases_as_interrupted() {
    let server = FakeServer::start(vec![Reply::sse_ending(
        &[&chunk(json!({"content": "begin"}), None)],
        End::Abort,
    )])
    .await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            on_usage: Some(usage_observer(&log, None)),
            ..ProviderOptions::default()
        },
    );
    let (cx, _guard) = cx_of(&provider);
    let (kinds, error) = read_all(&provider, &cx).await;
    assert_eq!(kinds, [ProviderDeltaKind::Text]);
    let error = error.expect("the stream broke");
    assert_eq!(
        llm_error_of(&error)
            .expect("llm")
            .classified
            .as_ref()
            .map(|f| f.reason),
        Some(ProviderFailureReason::Connection)
    );
    // No usage was observed, and the reservation went back exactly once, from
    // the stream's own `finally` (the later `aclose` adds nothing).
    assert_eq!(
        events(&log),
        [
            "reserve m-1 stream prompt=12 max=4096 cost=None",
            "release res-1 Interrupted (the request ended without a usage report)",
        ]
    );
}

#[tokio::test]
async fn a_cancelled_stream_releases_once_as_interrupted_and_ends() {
    let server = FakeServer::start(vec![Reply::sse_ending(
        &[&chunk(json!({"content": "begin"}), None)],
        End::Hang,
    )])
    .await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            ..ProviderOptions::default()
        },
    );
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    stream.next(&cx).await.expect("first").expect("an item");

    let signal = CancelSignal::new();
    signal.request();
    let outcome = cancellable_task(&signal, stream.next(&cx)).await;
    assert!(outcome.is_err(), "the await was cancelled");
    // The generator took the cancellation: its `finally` released, awaited,
    // before the cancellation went on.
    assert_eq!(
        events(&log),
        [
            "reserve m-1 stream prompt=12 max=4096 cost=None",
            "release res-1 Interrupted (the request ended without a usage report)",
        ]
    );
    assert!(server.wait_all_closed(Duration::from_secs(2)).await);
    assert!(stream.next(&cx).await.expect("over").is_none());
    stream.aclose(&cx).await.expect("closed");
    assert_eq!(events(&log).len(), 2, "released once");
}

#[tokio::test]
async fn a_cancelled_plain_call_releases_once_as_interrupted() {
    let server = FakeServer::start(vec![Reply::Silent]).await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            ..ProviderOptions::default()
        },
    );
    let (cx, _guard) = cx_of(&provider);
    let signal = CancelSignal::new();
    let call = provider.complete_text(&cx, request());
    // Let the request go out, then cancel.
    let canceller = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        signal.request();
    };
    let (outcome, ()) = tokio::join!(cancellable_task(&signal, call), canceller);
    assert!(outcome.is_err(), "cancelled");
    assert_eq!(
        events(&log),
        [
            "reserve m-1 text prompt=12 max=4096 cost=None",
            "release res-1 Interrupted (the request ended without a usage report)",
        ]
    );
    assert!(server.wait_all_closed(Duration::from_secs(2)).await);
}

#[tokio::test]
async fn a_cancellation_inside_a_callback_reaches_the_callback_and_the_finally_still_runs() {
    // `on_usage` never returns; the cancellation is thrown into it (the
    // callback ends cancelled), then the release of the reservation runs.
    let server = FakeServer::start(vec![answer_reply()]).await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            on_usage: Some(usage_observer(&log, Some("hang"))),
            ..ProviderOptions::default()
        },
    );
    let (cx, _guard) = cx_of(&provider);
    let signal = CancelSignal::new();
    let call = provider.complete_text(&cx, request());
    let canceller = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        signal.request();
    };
    let (outcome, ()) = tokio::join!(cancellable_task(&signal, call), canceller);
    assert!(outcome.is_err(), "cancelled");
    assert_eq!(
        events(&log),
        [
            "reserve m-1 text prompt=12 max=4096 cost=None",
            "usage fake m-1 text in=10 out=2",
            "release res-1 Interrupted (the request ended without a usage report)",
        ]
    );
}

#[tokio::test]
async fn a_cancellation_inside_reserve_reaches_it_and_nothing_is_released() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let log = log();
    let mut admission = Admission::new(&log);
    admission.reserve = Verdict::Hang;
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(admission.of()),
            ..ProviderOptions::default()
        },
    );
    let (cx, _guard) = cx_of(&provider);
    let signal = CancelSignal::new();
    let call = provider.complete_text(&cx, request());
    let canceller = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        signal.request();
    };
    let (outcome, ()) = tokio::join!(cancellable_task(&signal, call), canceller);
    assert!(outcome.is_err(), "cancelled");
    assert_eq!(
        events(&log),
        ["reserve m-1 text prompt=12 max=4096 cost=None"],
        "no reservation, so no release"
    );
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_refused_reservation_is_a_budget_failure_and_nothing_is_sent() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let log = log();
    let mut admission = Admission::new(&log);
    admission.reserve = Verdict::Refuse("daily cap", Some(30.0));
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(admission.of()),
            ..ProviderOptions::default()
        },
    );
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("refused");
    let llm = error.llm().expect("llm");
    assert_eq!(llm.kind, LlmErrorKind::Provider);
    assert_eq!(llm.message, "fake: refused by the spend budget: daily cap");
    let failure = llm.classified.as_ref().expect("a verdict");
    assert_eq!(failure.reason, ProviderFailureReason::Budget);
    assert!(!failure.retryable);
    assert_eq!(failure.retry_after_seconds, Some(30.0));
    assert!(server.requests().is_empty(), "no request left");
    assert_eq!(events(&log).len(), 1, "nothing to settle or release");

    // The stream says the same at its first item.
    let (cx, _guard) = cx_of(&provider);
    let (kinds, error) = read_all(&provider, &cx).await;
    assert!(kinds.is_empty());
    assert_eq!(
        llm_error_of(&error.expect("refused"))
            .expect("llm")
            .classified
            .as_ref()
            .map(|f| f.reason),
        Some(ProviderFailureReason::Budget)
    );
}

#[tokio::test]
async fn a_reserve_that_raises_propagates_as_it_is() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let log = log();
    let mut admission = Admission::new(&log);
    admission.reserve = Verdict::Raise("ledger down");
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(admission.of()),
            ..ProviderOptions::default()
        },
    );
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("raised");
    let protocore_openai::ProviderError::Host(raised) = error else {
        panic!("the callback's exception, not an LLM error");
    };
    assert!(raised.is_instance("builtins.RuntimeError"));
    assert_eq!(raised.raised().message(), "ledger down");
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_reserve_that_returns_none_needs_no_accounting() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let log = log();
    let mut admission = Admission::new(&log);
    admission.reserve = Verdict::Skip;
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(admission.of()),
            ..ProviderOptions::default()
        },
    );
    provider
        .complete_text_async(&request())
        .await
        .expect("an answer");
    assert_eq!(events(&log).len(), 1, "no settle, no release");
}

#[tokio::test]
async fn a_ledger_that_cannot_settle_or_release_does_not_change_the_outcome() {
    let server = FakeServer::start(vec![answer_reply(), Reply::json(500, "{}")]).await;
    let log = log();
    let mut admission = Admission::new(&log);
    admission.settle = Verdict::Raise("booked nothing");
    admission.release = Verdict::Raise("lost it");
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(admission.of()),
            ..ProviderOptions::default()
        },
    );
    provider
        .complete_text_async(&request())
        .await
        .expect("the answer stands");
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("the refusal stays the error");
    assert_eq!(error.llm().expect("llm").kind, LlmErrorKind::Provider);
    assert!(
        events(&log)
            .iter()
            .any(|e| e.starts_with("release res-1 Refused"))
    );
}

#[tokio::test]
async fn a_settle_that_is_cancelled_cancels_the_call() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let log = log();
    let mut admission = Admission::new(&log);
    admission.settle = Verdict::Cancel;
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(admission.of()),
            ..ProviderOptions::default()
        },
    );
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("cancelled");
    assert!(error.is_cancelled());
    // Settled was set before the call went out: nothing is released after.
    assert!(!events(&log).iter().any(|e| e.starts_with("release")));
}

// The observers --------------------------------------------------------------

#[tokio::test]
async fn an_observer_that_raises_is_logged_and_the_answer_stands() {
    let server = FakeServer::start(vec![answer_reply(), Reply::json(400, "{}")]).await;
    let log = log();
    let seen = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
    let provider = built(
        &server,
        ProviderOptions {
            on_usage: Some(usage_observer(&log, Some("ledger offline"))),
            on_failure: Some(failure_observer(&log, Some("sink offline"), seen)),
            ..ProviderOptions::default()
        },
    );
    provider
        .complete_text_async(&request())
        .await
        .expect("the answer stands");
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("the refusal stays the error");
    assert_eq!(error.llm().expect("llm").kind, LlmErrorKind::Provider);
    assert_eq!(
        events(&log),
        ["usage fake m-1 text in=10 out=2", "failure 400"]
    );
}

#[tokio::test]
async fn an_observer_that_is_cancelled_cancels_the_call() {
    let server = FakeServer::start(vec![answer_reply(), Reply::json(400, "{}")]).await;
    let log = log();
    let seen = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
    let provider = built(
        &server,
        ProviderOptions {
            on_usage: Some(usage_observer(&log, Some("cancel"))),
            on_failure: Some(failure_observer(&log, Some("cancel"), seen)),
            ..ProviderOptions::default()
        },
    );
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("cancelled");
    assert!(error.is_cancelled());
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("cancelled, not the refusal");
    assert!(error.is_cancelled());
}

#[tokio::test]
async fn the_failure_observer_hears_a_refusal_inside_a_200_stream() {
    let server = FakeServer::start(vec![Reply::sse(&[
        &json!({"error": {"message": "overloaded", "code": 503}}).to_string(),
    ])])
    .await;
    let log = log();
    let seen = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            on_failure: Some(failure_observer(&log, None, seen.clone())),
            ..ProviderOptions::default()
        },
    );
    let (cx, _guard) = cx_of(&provider);
    let (_, error) = read_all(&provider, &cx).await;
    assert!(error.is_some());
    assert_eq!(seen.with(|all| all[0].status), 503);
    // An error after the 200 is not a refused request: the reservation is
    // released as interrupted.
    assert!(
        events(&log)
            .last()
            .expect("events")
            .starts_with("release res-1 Interrupted")
    );
}

// The price table ------------------------------------------------------------

fn pricing(log: &Log, raise: bool) -> PricingLookup {
    let log = log.clone();
    Arc::new(move |_host: &Host, model: &str| {
        note(&log, format!("pricing {model}"));
        if raise {
            return ready(Err(exception("builtins.KeyError", "no such model")));
        }
        let price: Arc<dyn Price> = Arc::new(ModelPricing {
            input: 1_000_000.0,
            output: 2_000_000.0,
            cached_input: None,
            cache_write: None,
            reasoning: None,
        });
        ready(Ok(Some(price)))
    })
}

#[tokio::test]
async fn the_price_table_prices_the_estimate_and_the_usage() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            pricing: Some(pricing(&log, false)),
            ..ProviderOptions::default()
        },
    );
    let response = provider
        .complete_text_async(&request())
        .await
        .expect("an answer");
    // 10 in at 1/token + 2 out at 2/token.
    assert_eq!(response.usage.response_cost_usd, Some(14.0));
    assert_eq!(
        events(&log),
        [
            "pricing m-1",
            "reserve m-1 text prompt=12 max=4096 cost=Some(8204.0)",
            "pricing m-1",
            "settle res-1 complete=true cost=Some(14.0)",
        ]
    );
}

#[tokio::test]
async fn a_server_reported_cost_is_not_priced_again() {
    let server = FakeServer::start(vec![Reply::json(
        200,
        r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":10,"completion_tokens":2,"cost":0.5}}"#,
    )])
    .await;
    let log = log();
    let provider = built(
        &server,
        ProviderOptions {
            pricing: Some(pricing(&log, false)),
            ..ProviderOptions::default()
        },
    );
    let response = provider
        .complete_text_async(&request())
        .await
        .expect("an answer");
    assert_eq!(response.usage.response_cost_usd, Some(0.5));
    assert!(
        events(&log).is_empty(),
        "no lookup without an admission or a need"
    );
}

#[tokio::test]
async fn a_price_lookup_that_raises_propagates_before_and_after_the_request() {
    let log = log();
    // Before: the estimate for the admission asks for the price.
    let server = FakeServer::start(vec![answer_reply()]).await;
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log).of()),
            pricing: Some(pricing(&log, true)),
            ..ProviderOptions::default()
        },
    );
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("raised");
    assert!(
        matches!(&error, protocore_openai::ProviderError::Host(e) if e.is_instance("builtins.KeyError"))
    );
    assert!(server.requests().is_empty());

    // After: no admission, so the lookup happens when the usage is priced; the
    // answer is lost to the exception, as in the reference.
    let log2 = self::log();
    let server = FakeServer::start(vec![answer_reply()]).await;
    let provider = built(
        &server,
        ProviderOptions {
            admission: Some(Admission::new(&log2).of()),
            pricing: Some(Arc::new(|_: &Host, _: &str| {
                static CALLS: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                ready(
                    if CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        Ok(None)
                    } else {
                        Err(exception("builtins.KeyError", "gone"))
                    },
                )
            })),
            ..ProviderOptions::default()
        },
    );
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("raised");
    assert!(
        matches!(&error, protocore_openai::ProviderError::Host(e) if e.is_instance("builtins.KeyError"))
    );
    // The reservation went back: the call did not settle.
    assert!(
        events(&log2)
            .last()
            .expect("events")
            .starts_with("release res-1 Interrupted")
    );
}

// The image loader -----------------------------------------------------------

fn image_spec(server: &FakeServer) -> EndpointSpec {
    let mut spec = spec(server);
    spec.capabilities.images = Some(ImageLimits {
        max_images: Some(4),
        max_bytes: None,
        mime_types: None,
    });
    spec
}

fn with_image() -> LLMRequest {
    let mut message = Message::text_message(MessageRole::User, "look");
    message
        .content_blocks
        .push(protocore::contracts::types::ContentBlock::ImageRef(
            ImageRefBlock {
                blob_ref: "blob-1".into(),
                mime_type: "image/png".into(),
            },
        ));
    LLMRequest::new("m-1", vec![message])
}

#[tokio::test]
async fn an_image_loader_that_raises_turns_the_image_into_a_note() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let loader: protocore_openai::wire::ImageLoader = Arc::new(|_host, blob: String| {
        native(async move { Err(exception("builtins.KeyError", &format!("no {blob}"))) })
    });
    let provider = OpenAiCompatProvider::new(
        image_spec(&server),
        ProviderOptions {
            image_loader: Some(loader),
            ..ProviderOptions::default()
        },
    )
    .expect("provider");
    provider
        .complete_text_async(&with_image())
        .await
        .expect("an answer");
    let body = server.requests()[0].json();
    assert_eq!(
        body["messages"][0]["content"],
        "look\n[image not sent, it could not be loaded: blob-1]"
    );
}

#[tokio::test]
async fn an_image_loader_that_is_cancelled_cancels_the_call() {
    let server = FakeServer::start(vec![answer_reply()]).await;
    let loader: protocore_openai::wire::ImageLoader =
        Arc::new(|_host, _blob: String| native(async move { Err(PortError::cancelled()) }));
    let provider = OpenAiCompatProvider::new(
        image_spec(&server),
        ProviderOptions {
            image_loader: Some(loader),
            ..ProviderOptions::default()
        },
    )
    .expect("provider");
    let error = provider
        .complete_text_async(&with_image())
        .await
        .expect_err("cancelled");
    assert!(error.is_cancelled());
    assert!(server.requests().is_empty());
}

// a stream the loop cut ------------------------------------------------------

fn cut_short_call_reply() -> Reply {
    Reply::sse(&[
        &json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "a",
            "function": {"name": "A", "arguments": "{\"k\": 1"}}]}}]})
        .to_string(),
        &chunk(json!({}), Some("length")),
        &usage_chunk(12, 30),
    ])
}

fn admitted(server: &FakeServer, log: &Log) -> (OpenAiCompatProvider, Admission) {
    admitted_with(server, log, None)
}

/// [`admitted`] with a usage observer that raises `raise` ("cancel" included).
fn admitted_with(
    server: &FakeServer,
    log: &Log,
    raise: Option<&'static str>,
) -> (OpenAiCompatProvider, Admission) {
    let admission = Admission::new(log);
    let provider = built(
        server,
        ProviderOptions {
            admission: Some(Arc::new(Admission {
                log: log.clone(),
                reserve: admission.reserve.clone(),
                settle: admission.settle.clone(),
                release: admission.release.clone(),
                seen: admission.seen.clone(),
            })),
            on_usage: Some(usage_observer(log, raise)),
            ..ProviderOptions::default()
        },
    );
    (provider, admission)
}

#[tokio::test]
async fn a_stream_closed_after_its_usage_but_not_as_a_cut_is_released() {
    let server = FakeServer::start(vec![cut_short_call_reply()]).await;
    let log = log();
    let (provider, admission) = admitted(&server, &log);
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    loop {
        match stream.next(&cx).await.expect("an item") {
            Some(StreamItem::Delta(d)) if d.kind == ProviderDeltaKind::ToolUseStop => break,
            Some(_) => {}
            None => panic!("no stop"),
        }
    }
    stream.aclose(&cx).await.expect("closed");
    let events = events(&log);
    assert_eq!(
        events.last().map(String::as_str),
        Some("release res-1 Interrupted (the request ended without a usage report)")
    );
    assert!(admission.seen.with(|all| all.is_empty()));
}

#[tokio::test]
async fn a_stream_cut_after_its_usage_settles_what_the_server_reported() {
    let server = FakeServer::start(vec![cut_short_call_reply()]).await;
    let log = log();
    let (provider, admission) = admitted(&server, &log);
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    loop {
        match stream.next(&cx).await.expect("an item") {
            Some(StreamItem::Delta(d)) if d.kind == ProviderDeltaKind::ToolUseStop => break,
            Some(_) => {}
            None => panic!("no stop"),
        }
    }
    let mut notice = StreamCutNotice::new(Some("tool_use".into()));
    stream.aclose_cut(&cx, &mut notice).await.expect("closed");
    let booked = admission.seen.with(|all| all.clone());
    assert_eq!(booked.len(), 1);
    // The server sent its finish, so the loop's is not put on the settlement.
    assert_eq!(booked[0].1["finish_reason"], Value::Null);
    assert_eq!(booked[0].1["complete"], true);
    assert_eq!(booked[0].1["estimated"], false);
    assert_eq!(booked[0].1["usage"]["output_tokens"], 30);
    assert!(events(&log).iter().all(|e| !e.starts_with("release")));
    assert!(!notice.estimated);
    let usage = notice.usage.expect("recorded");
    assert_eq!(
        (
            usage["input_tokens"].as_i64(),
            usage["output_tokens"].as_i64()
        ),
        (Some(12), Some(30))
    );
}

#[tokio::test]
async fn a_stream_cut_mid_output_is_settled_with_an_estimate() {
    let long = "x".repeat(40);
    let body: Vec<String> = (0..5)
        .map(|_| chunk(json!({"content": long}), None))
        .collect();
    let parts: Vec<&str> = body.iter().map(String::as_str).collect();
    let server = FakeServer::start(vec![Reply::sse_ending(&parts, End::Hang)]).await;
    let log = log();
    let (provider, admission) = admitted(&server, &log);
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    for _ in 0..2 {
        let Some(StreamItem::Delta(d)) = stream.next(&cx).await.expect("an item") else {
            panic!("no delta")
        };
        assert_eq!(d.kind, ProviderDeltaKind::Text);
    }
    let mut notice = StreamCutNotice::new(Some("length".into()));
    stream.aclose_cut(&cx, &mut notice).await.expect("closed");
    assert!(events(&log).iter().all(|e| !e.starts_with("release")));
    let booked = admission.seen.with(|all| all.clone());
    assert_eq!(booked.len(), 1);
    let settled = &booked[0].1;
    // The server never finished the call: the settlement carries the loop's.
    assert_eq!(settled["finish_reason"], "length");
    assert_eq!(settled["complete"], false);
    assert_eq!(settled["estimated"], true);
    assert_eq!(settled["raw"], json!({}));
    assert!(settled["usage"]["output_tokens"].as_i64() > Some(0));
    assert!(settled["usage"]["input_tokens"].as_i64() > Some(0));
    assert!(
        settled["usage"]
            .as_object()
            .expect("a map")
            .values()
            .all(Value::is_number)
    );
    assert!(
        events(&log)
            .iter()
            .any(|e| e.starts_with("usage fake m-1 stream"))
    );
    assert!(notice.estimated);
    assert_eq!(notice.usage.as_ref(), settled["usage"].as_object());
}

#[tokio::test]
async fn a_stream_cut_before_any_output_releases_its_reservation_as_interrupted() {
    let chunks = [
        chunk(json!({"role": "assistant"}), None),
        chunk(json!({"content": "x"}), None),
    ];
    let parts: Vec<&str> = chunks.iter().map(String::as_str).collect();
    let server = FakeServer::start(vec![Reply::sse_ending(&parts, End::Hang)]).await;
    let log = log();
    let (provider, admission) = admitted(&server, &log);
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    let Some(StreamItem::Delta(first)) = stream.next(&cx).await.expect("an item") else {
        panic!("no delta")
    };
    assert_eq!(first.kind, ProviderDeltaKind::Progress);
    let mut notice = StreamCutNotice::default();
    stream.aclose_cut(&cx, &mut notice).await.expect("closed");
    assert_eq!(
        events(&log).last().map(String::as_str),
        Some("release res-1 Interrupted (the request ended without a usage report)")
    );
    assert!(admission.seen.with(|all| all.is_empty()));
    assert_eq!(notice.usage, None);
}

#[tokio::test]
async fn a_cut_whose_settlement_fails_still_releases_the_reservation() {
    // The usage observer is cancelled before the ledger is asked to settle:
    // the release the pin runs in the `finally` of `stream_with_tools` is made
    // all the same, and the cancellation is what the close tells.
    let long = "x".repeat(40);
    let body: Vec<String> = (0..5)
        .map(|_| chunk(json!({"content": long}), None))
        .collect();
    let parts: Vec<&str> = body.iter().map(String::as_str).collect();
    let server = FakeServer::start(vec![Reply::sse_ending(&parts, End::Hang)]).await;
    let log = log();
    let (provider, admission) = admitted_with(&server, &log, Some("cancel"));
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    for _ in 0..2 {
        stream.next(&cx).await.expect("an item").expect("a delta");
    }
    let mut notice = StreamCutNotice::new(Some("length".into()));
    let closed = stream.aclose_cut(&cx, &mut notice).await;
    assert!(
        closed
            .as_ref()
            .is_err_and(|error| protocore::exec::cancel::IsCancelled::is_cancelled(error)),
        "the cancellation is told"
    );
    assert!(admission.seen.with(|all| all.is_empty()), "nothing settled");
    assert_eq!(
        events(&log).last().map(String::as_str),
        Some("release res-1 Interrupted (the request ended without a usage report)")
    );
}
