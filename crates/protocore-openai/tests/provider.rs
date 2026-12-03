// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The native provider against a fake server on a local socket: plain and
//! streamed answers, tool calls in pieces, a stream cut off, refusals and how
//! they are classified, timeouts, and a cancellation in the middle of a
//! stream that must close its connection.

pub mod support;

use std::sync::Arc;
use std::time::Duration;

use protocore::contracts::llm::{
    LLMRequest, LlmError, LlmErrorKind, ProviderDelta, ProviderDeltaKind, ProviderFailureReason,
};
use protocore::contracts::types::{Message, MessageRole};
use protocore::exec::cancel::{CancelSignal, cancellable_task};
use protocore::ports::PortError;
use protocore::ports::drive::CallCx;
use protocore::ports::llm::{LlmProvider, StreamItem};
use protocore_openai::provider::{ProviderOptions, llm_error_of};
use protocore_openai::{EndpointSpec, OpenAiCompatProvider};
use serde_json::{Value, json};
use support::cx::cx_with;
use support::{End, FakeServer, Part, Reply};

fn spec(server: &FakeServer) -> EndpointSpec {
    let mut spec = EndpointSpec::new("fake", server.base_url());
    spec.api_key = protocore_openai::spec::ApiKey::new("sk-test");
    spec.timeout_seconds = 5.0;
    spec.connect_timeout_seconds = 2.0;
    spec
}

fn provider(spec: EndpointSpec) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(spec, ProviderOptions::default()).expect("provider")
}

fn request() -> LLMRequest {
    LLMRequest::new(
        "m-1",
        vec![Message::text_message(MessageRole::User, "hello")],
    )
}

fn cx_of(provider: &OpenAiCompatProvider) -> (CallCx, Box<dyn std::any::Any>) {
    cx_with(Arc::new(provider.clone()), support::cx::memory_blobs())
}

/// The deltas of a stream until it ends, and the error that ended it.
async fn drain(
    provider: &OpenAiCompatProvider,
    request: LLMRequest,
) -> (Vec<ProviderDelta>, Option<PortError>) {
    let (cx, _guard) = cx_of(provider);
    let mut stream = provider
        .stream_with_tools(&cx, request)
        .await
        .expect("a stream");
    let mut deltas = Vec::new();
    loop {
        match stream.next(&cx).await {
            Ok(Some(StreamItem::Delta(delta))) => deltas.push(delta),
            Ok(Some(StreamItem::Event(_))) => unreachable!("a provider streams deltas"),
            Ok(None) => return (deltas, None),
            Err(error) => return (deltas, Some(error)),
        }
    }
}

fn kinds(deltas: &[ProviderDelta]) -> Vec<ProviderDeltaKind> {
    deltas.iter().map(|d| d.kind).collect()
}

fn chunk(delta: Value, finish: Option<&str>) -> String {
    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}).to_string()
}

fn usage_chunk(prompt: i64, completion: i64) -> String {
    json!({"choices": [], "usage": {"prompt_tokens": prompt, "completion_tokens": completion}})
        .to_string()
}

fn verdict(error: &LlmError) -> (ProviderFailureReason, bool, Option<f64>) {
    let failure = error.classified.as_ref().expect("a classified error");
    (
        failure.reason,
        failure.retryable,
        failure.retry_after_seconds,
    )
}

// A plain answer --------------------------------------------------------------

#[tokio::test]
async fn a_plain_answer_is_an_llm_response() {
    let server = FakeServer::start(vec![Reply::json(
        200,
        r#"{"choices":[{"message":{"content":"hi there"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":11,"completion_tokens":3,
                     "prompt_tokens_details":{"cached_tokens":4}}}"#,
    )])
    .await;
    let provider = provider(spec(&server));
    let response = provider
        .complete_text_async(&request())
        .await
        .expect("answer");
    assert_eq!(response.message.text(), "hi there");
    assert_eq!(response.usage.input_tokens, 11);
    assert_eq!(response.usage.output_tokens, 3);
    assert_eq!(response.usage.cache_read_tokens, 4);
    assert_eq!(response.usage.cached_tokens, Some(4));

    let seen = server.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/v1/chat/completions");
    assert_eq!(seen[0].headers["authorization"], "Bearer sk-test");
    assert_eq!(seen[0].headers["content-type"], "application/json");
    let body = seen[0].json();
    assert_eq!(body["model"], "m-1");
    assert_eq!(body["stream"], false);
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": "hello"}])
    );
    assert!(
        body.get("stream_options").is_none(),
        "no usage option on a plain call"
    );
}

#[tokio::test]
async fn a_length_finish_is_max_tokens() {
    let server = FakeServer::start(vec![Reply::json(
        200,
        r#"{"choices":[{"message":{"content":[{"type":"text","text":"cu"},{"text":"t"}]},"finish_reason":"length"}]}"#,
    )])
    .await;
    let response = provider(spec(&server))
        .complete_text_async(&request())
        .await
        .expect("answer");
    assert_eq!(response.message.text(), "cut");
    assert_eq!(
        response.stop_reason,
        protocore::contracts::types::StopReason::MaxTokens
    );
}

// Streams ---------------------------------------------------------------------

#[tokio::test]
async fn a_streamed_answer_ends_with_usage_and_finish() {
    let events = [
        chunk(json!({"role": "assistant", "content": ""}), None),
        chunk(json!({"content": "Hel"}), None),
        chunk(json!({"content": "lo"}), None),
        chunk(json!({}), Some("stop")),
        usage_chunk(7, 2),
        "[DONE]".to_owned(),
    ];
    let events: Vec<&str> = events.iter().map(String::as_str).collect();
    let server = FakeServer::start(vec![Reply::sse(&events)]).await;
    let provider = provider(spec(&server));
    let (deltas, error) = drain(&provider, request()).await;
    assert!(error.is_none());
    assert_eq!(
        kinds(&deltas),
        [
            ProviderDeltaKind::Progress,
            ProviderDeltaKind::Text,
            ProviderDeltaKind::Text,
            ProviderDeltaKind::Usage,
            ProviderDeltaKind::Finish,
        ]
    );
    let text: String = deltas.iter().filter_map(|d| d.content.clone()).collect();
    assert_eq!(text, "Hello");
    let usage = deltas[3].usage.as_ref().expect("usage");
    assert_eq!(
        (
            usage["input_tokens"].as_i64(),
            usage["output_tokens"].as_i64()
        ),
        (Some(7), Some(2))
    );
    assert_eq!(
        deltas[4].finish_reason,
        Some(protocore::contracts::llm::FinishReason::Stop)
    );
    let body = server.requests()[0].json();
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"], json!({"include_usage": true}));
}

#[tokio::test]
async fn tool_calls_arrive_in_pieces_and_stop_once_whole() {
    let events = [
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_a", "type": "function",
                "function": {"name": "lookup", "arguments": ""}}]}),
            None,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"q\": \"ru"}}]}),
            None,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "st\"}"}}]}),
            None,
        ),
        chunk(
            json!({"tool_calls": [{"index": 1, "id": "call_b",
                "function": {"name": "other", "arguments": "{}"}}]}),
            None,
        ),
        chunk(json!({}), Some("tool_calls")),
        usage_chunk(20, 9),
        "[DONE]".to_owned(),
    ];
    let events: Vec<&str> = events.iter().map(String::as_str).collect();
    let server = FakeServer::start(vec![Reply::sse(&events)]).await;
    let (deltas, error) = drain(&provider(spec(&server)), request()).await;
    assert!(error.is_none());
    assert_eq!(
        kinds(&deltas),
        [
            ProviderDeltaKind::ToolUseStart,
            ProviderDeltaKind::ToolUseInput,
            ProviderDeltaKind::ToolUseInput,
            ProviderDeltaKind::ToolUseStart,
            ProviderDeltaKind::ToolUseInput,
            ProviderDeltaKind::ToolUseStop,
            ProviderDeltaKind::ToolUseStop,
            ProviderDeltaKind::Usage,
            ProviderDeltaKind::Finish,
        ]
    );
    let stops: Vec<&ProviderDelta> = deltas
        .iter()
        .filter(|d| d.kind == ProviderDeltaKind::ToolUseStop)
        .collect();
    assert_eq!(stops[0].tool_call_id.as_deref(), Some("call_a"));
    assert_eq!(stops[0].tool_input_final.as_ref().unwrap()["q"], "rust");
    assert!(!stops[0].args_partial_truncated);
    assert_eq!(stops[1].tool_name.as_deref(), Some("other"));
    assert_eq!(
        deltas.last().unwrap().finish_reason,
        Some(protocore::contracts::llm::FinishReason::ToolUse)
    );
}

#[tokio::test]
async fn comments_and_split_events_are_read() {
    // An event cut in the middle of a line, and a comment between events.
    let first = chunk(json!({"content": "ok"}), None);
    let (head, tail) = first.split_at(12);
    let server = FakeServer::start(vec![Reply::Sse {
        parts: vec![
            Part::Chunk(": keep-alive\n\n".into()),
            Part::Chunk(format!("data: {head}")),
            Part::Pause(Duration::from_millis(20)),
            Part::Chunk(format!("{tail}\n\n")),
            Part::Chunk(format!("data: {}\n\n", chunk(json!({}), Some("stop")))),
            Part::Chunk("data: [DONE]\n\n".into()),
        ],
        end: End::Clean,
    }])
    .await;
    let (deltas, error) = drain(&provider(spec(&server)), request()).await;
    assert!(error.is_none());
    assert_eq!(
        kinds(&deltas),
        [
            ProviderDeltaKind::Progress,
            ProviderDeltaKind::Text,
            ProviderDeltaKind::Usage,
            ProviderDeltaKind::Finish,
        ]
    );
}

#[tokio::test]
async fn a_stream_cut_mid_body_is_a_retryable_connection_error() {
    let first = chunk(json!({"content": "half"}), None);
    let server = FakeServer::start(vec![Reply::sse_ending(&[&first], End::Abort)]).await;
    let (deltas, error) = drain(&provider(spec(&server)), request()).await;
    assert_eq!(
        kinds(&deltas),
        [ProviderDeltaKind::Text],
        "what arrived is delivered"
    );
    let error = error.expect("the cut is an error");
    let llm = llm_error_of(&error).expect("an LLM error");
    assert_eq!(llm.kind, LlmErrorKind::Provider);
    let (reason, retryable, _) = verdict(llm);
    assert_eq!(
        (reason, retryable),
        (ProviderFailureReason::Connection, true)
    );
    assert!(llm.message.starts_with("fake: "), "{}", llm.message);
}

#[tokio::test]
async fn a_clean_end_without_done_or_finish_is_a_dropped_connection() {
    let first = chunk(json!({"content": "half"}), None);
    let server = FakeServer::start(vec![Reply::sse(&[&first])]).await;
    let (_, error) = drain(&provider(spec(&server)), request()).await;
    let error = error.expect("an error");
    let llm = llm_error_of(&error).unwrap();
    assert_eq!(
        llm.message,
        "fake: the stream ended before the response did"
    );
    assert_eq!(
        verdict(llm),
        (ProviderFailureReason::Connection, true, None)
    );
}

#[tokio::test]
async fn done_with_calls_and_no_finish_reason_reads_as_tool_use() {
    let events = [
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "c", "function": {"name": "f", "arguments": "{}"}}]}),
            None,
        ),
        "[DONE]".to_owned(),
    ];
    let events: Vec<&str> = events.iter().map(String::as_str).collect();
    let server = FakeServer::start(vec![Reply::sse(&events)]).await;
    let (deltas, error) = drain(&provider(spec(&server)), request()).await;
    assert!(error.is_none());
    assert_eq!(
        deltas.last().unwrap().finish_reason,
        Some(protocore::contracts::llm::FinishReason::ToolUse)
    );
}

#[tokio::test]
async fn an_error_inside_a_200_stream_is_a_refusal() {
    let server = FakeServer::start(vec![Reply::sse(&[
        r#"{"error":{"message":"slow down","code":429}}"#,
    ])])
    .await;
    let (_, error) = drain(&provider(spec(&server)), request()).await;
    let error = error.expect("an error");
    let llm = llm_error_of(&error).unwrap();
    assert_eq!(llm.kind, LlmErrorKind::RateLimit);
    assert_eq!(verdict(llm), (ProviderFailureReason::RateLimit, true, None));
}

// Refusals --------------------------------------------------------------------

#[tokio::test]
async fn a_429_carries_the_wait_the_server_asked_for_and_is_not_resent() {
    let server = FakeServer::start(vec![Reply::json_with(
        429,
        &[("Retry-After", "7")],
        r#"{"error":{"message":"Rate limit reached","type":"rate_limit_error"}}"#,
    )])
    .await;
    let provider = provider(spec(&server));
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("429")
        .llm()
        .cloned()
        .expect("an LLM error");
    assert_eq!(error.kind, LlmErrorKind::RateLimit);
    assert!(error.retryable);
    assert_eq!(
        verdict(&error),
        (ProviderFailureReason::RateLimit, true, Some(7.0))
    );
    assert_eq!(
        error.message,
        "fake: HTTP 429: Rate limit reached (rate_limit_error)".replace(" (rate_limit_error)", "")
    );
    assert_eq!(
        server.requests().len(),
        1,
        "the retry is the turn's, not the provider's"
    );

    // The same refusal on a stream.
    let (_, error) = drain(&provider, request()).await;
    let error = error.expect("429");
    let llm = llm_error_of(&error).unwrap();
    assert_eq!(
        verdict(llm),
        (ProviderFailureReason::RateLimit, true, Some(7.0))
    );
    assert!(error.is_instance("protocore.contracts.llm.LLMRateLimitError"));
    assert!(error.is_instance("protocore.contracts.llm.LLMError"));
}

#[tokio::test]
async fn a_500_is_a_retryable_server_error() {
    let server = FakeServer::start(vec![Reply::json(500, "upstream exploded")]).await;
    let error = provider(spec(&server))
        .complete_text_async(&request())
        .await
        .expect_err("500")
        .llm()
        .cloned()
        .expect("an LLM error");
    assert_eq!(error.kind, LlmErrorKind::Provider);
    assert_eq!(
        verdict(&error),
        (ProviderFailureReason::ServerError, true, None)
    );
    assert_eq!(error.message, "fake: HTTP 500: upstream exploded");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn a_503_with_a_date_for_retry_after_waits_that_long() {
    let date = httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(90));
    let server =
        FakeServer::start(vec![Reply::json_with(503, &[("Retry-After", &date)], "{}")]).await;
    let error = provider(spec(&server))
        .complete_text_async(&request())
        .await
        .expect_err("503")
        .llm()
        .cloned()
        .expect("an LLM error");
    let (reason, retryable, wait) = verdict(&error);
    assert_eq!(
        (reason, retryable),
        (ProviderFailureReason::Overloaded, true)
    );
    let wait = wait.expect("a wait");
    assert!((85.0..=90.0).contains(&wait), "{wait}");
}

#[tokio::test]
async fn a_400_is_not_retryable_and_a_constrained_one_may_fall_back() {
    let body = r#"{"error":{"message":"bad schema","type":"invalid_request_error"}}"#;
    let server = FakeServer::start(vec![Reply::json(400, body)]).await;
    let provider = provider(spec(&server));
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("400")
        .llm()
        .cloned()
        .expect("an LLM error");
    assert!(!error.retryable);
    assert_eq!(
        verdict(&error),
        (ProviderFailureReason::FormatError, false, None)
    );
    assert!(!error.classified.as_ref().unwrap().should_fallback);

    // A request that forced a tool is a constrained one.
    let mut forced = request();
    forced.tools = vec![
        serde_json::from_value(
            json!({"name": "plan", "description": "d", "parameters": {"type": "object"}}),
        )
        .expect("a tool"),
    ];
    forced
        .extra
        .insert("forced_tool_choice".into(), json!("plan"));
    let (_, error) = drain(&provider, forced).await;
    let error = error.expect("400");
    let llm = llm_error_of(&error).unwrap();
    assert!(llm.classified.as_ref().unwrap().should_fallback);
    assert_eq!(server.requests().len(), 2, "one call each, no resend");
}

#[tokio::test]
async fn a_401_is_an_auth_failure_and_a_context_overflow_carries_its_sizes() {
    let server = FakeServer::start(vec![
        Reply::json(401, r#"{"error":{"message":"bad key","code":"invalid_api_key"}}"#),
        Reply::json(
            400,
            r#"{"error":{"message":"This model's maximum context length is 8192 tokens. However, you requested 9000 tokens (7000 in the messages, 2000 in the completion)."}}"#,
        ),
    ])
    .await;
    let provider = provider(spec(&server));
    let auth = provider
        .complete_text_async(&request())
        .await
        .expect_err("401")
        .llm()
        .cloned()
        .expect("an LLM error");
    assert_eq!(verdict(&auth), (ProviderFailureReason::Auth, false, None));
    let overflow = provider
        .complete_text_async(&request())
        .await
        .expect_err("400")
        .llm()
        .cloned()
        .expect("an LLM error");
    assert_eq!(overflow.kind, LlmErrorKind::ContextWindowExceeded);
    assert_eq!(
        (
            overflow.context_window(),
            overflow.input_tokens(),
            overflow.requested_output_tokens()
        ),
        (Some(8192), Some(7000), Some(2000))
    );
}

// Timeouts --------------------------------------------------------------------

#[tokio::test]
async fn a_server_that_never_answers_is_a_read_timeout() {
    let server = FakeServer::start(vec![Reply::Silent]).await;
    let mut spec = spec(&server);
    spec.timeout_seconds = 0.3;
    let provider = provider(spec);
    let began = std::time::Instant::now();
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("timeout")
        .llm()
        .cloned()
        .expect("an LLM error");
    assert!(began.elapsed() < Duration::from_secs(3));
    assert_eq!(error.kind, LlmErrorKind::Timeout);
    assert_eq!(
        verdict(&error),
        (ProviderFailureReason::Timeout, true, None)
    );
    assert!(
        error.message.starts_with("fake: ReadTimeout: "),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn a_stalled_body_is_a_read_timeout_after_the_bytes_that_came() {
    let first = chunk(json!({"content": "slow"}), None);
    let server = FakeServer::start(vec![Reply::sse_ending(&[&first], End::Hang)]).await;
    let mut spec = spec(&server);
    spec.timeout_seconds = 0.3;
    let (deltas, error) = drain(&provider(spec), request()).await;
    assert_eq!(kinds(&deltas), [ProviderDeltaKind::Text]);
    let error = error.expect("timeout");
    assert!(error.is_instance("protocore.contracts.llm.LLMTimeoutError"));
    assert_eq!(
        verdict(llm_error_of(&error).unwrap()),
        (ProviderFailureReason::Timeout, true, None)
    );
}

#[tokio::test]
async fn a_connection_that_cannot_be_made_in_time_is_a_connect_timeout() {
    // A listener whose accept queue is full drops further SYNs: a connect to
    // it hangs, which is what a connect timeout is for.
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    socket.bind("127.0.0.1:0".parse().unwrap()).expect("bind");
    let addr = socket.local_addr().expect("addr");
    let _listener = socket.listen(1).expect("listen");
    let mut fillers = Vec::new();
    for _ in 0..4 {
        if let Ok(Ok(stream)) = tokio::time::timeout(
            Duration::from_millis(200),
            tokio::net::TcpStream::connect(addr),
        )
        .await
        {
            fillers.push(stream);
        }
    }
    let mut spec = EndpointSpec::new("fake", format!("http://{addr}/v1"));
    spec.connect_timeout_seconds = 0.3;
    spec.timeout_seconds = 5.0;
    let provider = provider(spec);
    let began = std::time::Instant::now();
    let error = provider
        .complete_text_async(&request())
        .await
        .expect_err("timeout")
        .llm()
        .cloned()
        .expect("an LLM error");
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(error.kind, LlmErrorKind::Timeout);
    assert!(
        error.message.starts_with("fake: ConnectTimeout: "),
        "{}",
        error.message
    );
    drop(fillers);
}

#[tokio::test]
async fn nothing_listening_is_a_connection_error() {
    let port = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let spec = EndpointSpec::new("fake", format!("http://127.0.0.1:{port}/v1"));
    let error = provider(spec)
        .complete_text_async(&request())
        .await
        .expect_err("refused")
        .llm()
        .cloned()
        .expect("an LLM error");
    assert_eq!(error.kind, LlmErrorKind::Provider);
    assert_eq!(
        verdict(&error),
        (ProviderFailureReason::Connection, true, None)
    );
    assert!(
        error.message.starts_with("fake: ConnectError: "),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn silence_before_the_first_line_is_resent_then_a_timeout() {
    let events = [
        chunk(json!({"content": "late"}), Some("stop")),
        "[DONE]".to_owned(),
    ];
    let events: Vec<&str> = events.iter().map(String::as_str).collect();

    // One silent attempt, then an answer: a progress delta and the same
    // request again.
    let server = FakeServer::start(vec![Reply::Silent, Reply::sse(&events)]).await;
    let mut spec_one = spec(&server);
    spec_one.first_byte_timeout_seconds = 0.3;
    spec_one.first_byte_retries = 1;
    let (deltas, error) = drain(&provider(spec_one), request()).await;
    assert!(error.is_none());
    assert_eq!(deltas[0].kind, ProviderDeltaKind::Progress);
    assert!(deltas.iter().any(|d| d.kind == ProviderDeltaKind::Text));
    let seen = server.requests();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[0].body, seen[1].body,
        "the identical bytes are sent again"
    );

    // Silence on every attempt: a timeout after the allowed resends.
    let silent = FakeServer::start(vec![Reply::Silent]).await;
    let mut spec_all = spec(&silent);
    spec_all.first_byte_timeout_seconds = 0.2;
    spec_all.first_byte_retries = 1;
    let (deltas, error) = drain(&provider(spec_all), request()).await;
    assert_eq!(kinds(&deltas), [ProviderDeltaKind::Progress]);
    let error = error.expect("timeout");
    let llm = llm_error_of(&error).unwrap();
    assert_eq!(llm.kind, LlmErrorKind::Timeout);
    assert_eq!(
        llm.message,
        "fake: no response byte within 0.2s on 2 identical attempt(s)"
    );
    assert_eq!(verdict(llm), (ProviderFailureReason::Timeout, true, None));
    assert_eq!(silent.requests().len(), 2);
}

// Cancellation ----------------------------------------------------------------

#[tokio::test]
async fn a_cancel_in_the_middle_of_a_stream_closes_the_connection() {
    let first = chunk(json!({"content": "begin"}), None);
    let server = FakeServer::start(vec![Reply::sse_ending(&[&first], End::Hang)]).await;
    let provider = provider(spec(&server));
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    let first = stream.next(&cx).await.expect("first").expect("an item");
    assert!(matches!(first, StreamItem::Delta(ref d) if d.kind == ProviderDeltaKind::Text));
    assert_eq!(server.open(), 1, "the stream holds its connection");

    // The turn's cancellation: a request on the drive's signal, consumed by
    // the await the stream is stood on.
    let signal = CancelSignal::new();
    signal.request();
    let waiting = stream.next(&cx);
    let outcome = cancellable_task(&signal, waiting).await;
    assert!(outcome.is_err(), "the await was cancelled");
    assert!(
        server.wait_all_closed(Duration::from_secs(2)).await,
        "the connection is closed once the cancelled call is dropped"
    );
    // A generator that took the cancellation is over.
    assert!(stream.next(&cx).await.expect("ended").is_none());
}

#[tokio::test]
async fn a_stream_dropped_without_aclose_closes_its_connection() {
    let first = chunk(json!({"content": "begin"}), None);
    let server = FakeServer::start(vec![Reply::sse_ending(&[&first], End::Hang)]).await;
    let provider = provider(spec(&server));
    let (cx, _guard) = cx_of(&provider);
    {
        let mut stream = provider
            .stream_with_tools(&cx, request())
            .await
            .expect("a stream");
        stream.next(&cx).await.expect("first");
        assert_eq!(server.open(), 1);
    }
    assert!(server.wait_all_closed(Duration::from_secs(2)).await);
}

#[tokio::test]
async fn aclose_closes_the_connection_and_the_stream_yields_nothing_after() {
    let first = chunk(json!({"content": "begin"}), None);
    let server = FakeServer::start(vec![Reply::sse_ending(&[&first], End::Hang)]).await;
    let provider = provider(spec(&server));
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    stream.next(&cx).await.expect("first");
    stream.aclose(&cx).await.expect("aclose");
    assert!(server.wait_all_closed(Duration::from_secs(2)).await);
    assert!(stream.next(&cx).await.expect("ended").is_none());
}

#[tokio::test]
async fn a_cancel_before_the_first_byte_closes_the_connection() {
    let server = FakeServer::start(vec![Reply::Silent]).await;
    let provider = provider(spec(&server));
    let (cx, _guard) = cx_of(&provider);
    let mut stream = provider
        .stream_with_tools(&cx, request())
        .await
        .expect("a stream");
    let signal = CancelSignal::new();
    let waiting = stream.next(&cx);
    let canceller = async {
        // Wait until the request is on the wire, then cancel.
        while server.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        signal.request();
    };
    let (outcome, ()) = tokio::join!(cancellable_task(&signal, waiting), canceller);
    assert!(outcome.is_err());
    assert!(server.wait_all_closed(Duration::from_secs(2)).await);
}

#[tokio::test]
async fn a_dropped_plain_call_closes_its_connection() {
    let server = FakeServer::start(vec![Reply::Silent]).await;
    let provider = provider(spec(&server));
    let req = request();
    let call = provider.complete_text_async(&req);
    let _ = tokio::time::timeout(Duration::from_millis(200), call).await;
    assert!(server.wait_all_closed(Duration::from_secs(2)).await);
}

// Request format --------------------------------------------------------------

#[tokio::test]
async fn the_body_carries_tools_thinking_extra_and_cache_fields() {
    let server = FakeServer::start(vec![Reply::json(
        200,
        r#"{"choices":[{"message":{"content":"x"}}]}"#,
    )])
    .await;
    let mut spec = spec(&server);
    spec.extra_body.insert("top_k".into(), json!(40));
    spec.capabilities.thinking = protocore_openai::spec::ThinkingDialect::Deepseek;
    spec.capabilities.cache_prompt = true;
    spec.cache_key_field = Some("prompt_cache_key".into());
    spec.cache_key_header = Some("x-session".into());
    spec.temperature = Some(0.2);
    let provider = provider(spec);
    let mut req = request();
    req.temperature = Some(0.9);
    req.max_tokens = 123;
    req.tools = vec![
        serde_json::from_value(json!({
            "name": "plan", "description": "Plan it",
            "parameters": {"type": "object", "properties": {"a": {"type": "string"}},
                           "required": ["a"], "additional_properties": false}
        }))
        .expect("a tool"),
    ];
    req.extra.insert("forced_tool_choice".into(), json!("plan"));
    req.extra.insert("enable_thinking".into(), json!(true));
    req.extra.insert("reasoning_effort".into(), json!("medium"));
    req.observability = Some(serde_json::from_value(json!({"session_id": "s-1"})).unwrap());
    provider.complete_text_async(&req).await.expect("answer");

    let seen = &server.requests()[0];
    assert_eq!(seen.headers["x-session"], "s-1");
    let body = seen.json();
    assert_eq!(body["top_k"], 40);
    assert_eq!(body["max_tokens"], 123);
    assert_eq!(body["temperature"], 0.2, "the endpoint's temperature wins");
    assert_eq!(body["thinking"], json!({"type": "enabled"}));
    assert_eq!(
        body["reasoning_effort"], "high",
        "medium is spelled high for DeepSeek"
    );
    assert_eq!(body["cache_prompt"], true);
    assert_eq!(body["prompt_cache_key"], "s-1");
    assert_eq!(
        body["tool_choice"],
        json!({"type": "function", "function": {"name": "plan"}})
    );
    assert_eq!(
        body["tools"],
        json!([{"type": "function", "function": {"name": "plan", "description": "Plan it",
            "parameters": {"type": "object", "properties": {"a": {"type": "string"}},
                           "required": ["a"], "additionalProperties": false}}}])
    );
    let keys: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        &keys[..5],
        ["top_k", "model", "messages", "max_tokens", "stream"]
    );
}

#[tokio::test]
async fn a_structured_reply_is_validated_and_returned_as_json_text() {
    let server = FakeServer::start(vec![
        Reply::json(
            200,
            r#"{"choices":[{"message":{"content":"Sure: {\"a\": 1, \"b\": \"é\"} done"}}]}"#,
        ),
        Reply::json(
            200,
            r#"{"choices":[{"message":{"content":"no object here"}}]}"#,
        ),
    ])
    .await;
    let provider = provider(spec(&server));
    let schema = json!({"type": "object"}).as_object().cloned().unwrap();
    let ok = provider
        .complete_structured_async(&request(), &schema)
        .await
        .expect("json");
    assert_eq!(ok.message.text(), r#"{"a": 1, "b": "é"}"#);
    assert_eq!(
        server.requests()[0].json()["response_format"],
        json!({"type": "json_object"})
    );
    let refused = provider
        .complete_structured_async(&request(), &schema)
        .await
        .expect_err("no object")
        .llm()
        .cloned()
        .expect("an LLM error");
    let failure = refused.classified.unwrap();
    assert_eq!(failure.reason, ProviderFailureReason::FormatError);
    assert!(failure.should_fallback && !failure.retryable);
}

#[tokio::test]
async fn the_api_key_is_not_in_debug_output() {
    let server = FakeServer::start(vec![Reply::json(200, "{}")]).await;
    let shown = format!("{:?}", spec(&server));
    assert!(!shown.contains("sk-test"), "{shown}");
}

#[tokio::test]
async fn the_count_to_close_calls_after_closes_them_and_never_reaches_the_wire() {
    let calls: Vec<String> = (0..3)
        .map(|i| {
            chunk(
                json!({"tool_calls": [{"index": i, "id": format!("c{i}"),
                    "function": {"name": "A", "arguments": "{}"}}]}),
                None,
            )
        })
        .collect();
    let finish = chunk(json!({}), Some("tool_calls"));
    let events: Vec<&str> = calls
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(finish.as_str()))
        .collect();
    let server = FakeServer::start(vec![Reply::sse(&events)]).await;
    let mut hinted = request();
    hinted.close_finished_tool_calls_after = Some(1);
    let (deltas, error) = drain(&provider(spec(&server)), hinted).await;
    assert!(error.is_none());
    let head: Vec<_> = deltas
        .iter()
        .filter(|d| d.tool_call_id.is_some())
        .take(4)
        .map(|d| (d.kind, d.tool_call_id.clone().unwrap_or_default()))
        .collect();
    assert_eq!(
        head,
        [
            (ProviderDeltaKind::ToolUseStart, "c0".to_owned()),
            (ProviderDeltaKind::ToolUseInput, "c0".to_owned()),
            (ProviderDeltaKind::ToolUseStop, "c0".to_owned()),
            (ProviderDeltaKind::ToolUseStart, "c1".to_owned()),
        ]
    );
    assert!(
        !server.requests()[0]
            .json()
            .to_string()
            .contains("close_finished")
    );
}
