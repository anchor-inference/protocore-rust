// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/openai_compat/provider.py @ bd26cea:
//! the reference provider for chat-completions servers, over `reqwest`.
//!
//! **No retries of its own** other than the first-byte resend, as in the
//! reference: the turn retries by the verdict a failure carries
//! (`ProviderFailure.retryable`, `retry_after_seconds`) under its
//! `LoopConstants`, so a retry here would double the attempts.
//!
//! **Cancellation** is cooperative, as `asyncio`'s is: the future of a call
//! ([`crate::host::run`]) counts the requests it is interrupted with, and the
//! call consumes them at its waits - a request on the network drops the
//! `reqwest` request and with it the connection, a request inside a callback
//! of the host is thrown into the callback - then runs its `finally` part
//! (the release of a reservation, with the callbacks it makes) and ends with
//! `CancelledError`. The stream keeps its response between `next` calls;
//! [`PortStream::aclose`] closes it and releases a reservation not settled.
//! A stream or a call dropped without either (a Rust caller that gave up)
//! releases from a task, with Rust callbacks only.
//!
//! The callbacks (`image_loader`, the observers, `admission`, `pricing`) are
//! given the [`Host`] of the call: the drive the host's code runs them in. No
//! lock is held in this module, and nothing here touches the host's thread:
//! the client lives on the runtime that polls the futures.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use protocore::contracts::llm::{
    LLMObservabilityContext, LLMRequest, LLMResponse, LLMResponseUsage, LlmError, LlmErrorKind,
    ProviderDelta, ProviderDeltaKind, ProviderFailure, ProviderFailureReason as R, StreamCutNotice,
    classify_transport_exception,
};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{ContentBlock, Message, MessageRole, StopReason, TextBlock};
use protocore::exec::cancel::{Interruptible, IsCancelled};
use protocore::json_utils::{
    DumpOptions, PyStr, Value as PyValue, dumps, structured_json_candidates,
};
use protocore::ports::drive::{CallCx, PortStream};
use protocore::ports::llm::{LlmProvider, ProviderStream, RequestTokenCounter, StreamItem};
use protocore::ports::{HostValue, PortError, PortFuture, Raised, ready};
use protocore::providers::spend::{
    ModelPricing, SpendEnd, SpendEstimate, SpendRefused, SpendSettlement, budget_error,
};
use protocore::runtime::token_counting::estimate_tokens;
use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};

use crate::failures::{classify_failure, error_for_response, read_error_body, stream_error_status};
use crate::host::{self, Host, Waited};
use crate::http::{
    BodyError, BodyPart, build_client, header_map, read_head, read_limited, request_header_map,
    too_large, transport_error, with_headers,
};
use crate::spec::{EndpointSpec, SpecError};
use crate::stream::{
    AssemblerOptions, BodyLines, SseDecoder, SseItem, StreamAssembler, map_finish, normalize_usage,
};
use crate::tokenize::TokenizeCounter;
use crate::transport::{HostBody, HostLine, ReadLimits};
use crate::util::{head, json_dumps, json_loads, py_str, truthy};
use crate::wire::{
    ImageLoader, apply_cache_control, apply_thinking, messages_to_wire, reasoning_envelope,
    tool_choice_for, tools_to_wire,
};

const LOGGER: &str = "protocore.providers.openai_compat.provider";

/// `_OBSERVED_BODY_CHARS`.
const OBSERVED_BODY_CHARS: usize = 4_000;
/// `_KEPT_HEADERS`.
const KEPT_HEADERS: &[&str] = &[
    "retry-after",
    "retry-after-ms",
    "x-ratelimit-reset-requests",
    "x-ratelimit-reset-tokens",
];

/// `CallPurpose`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallPurpose {
    /// A streamed call (`stream_with_tools`).
    Stream,
    /// A whole-text call (`complete_text`).
    Text,
    /// A structured-output call (`complete_structured`).
    Structured,
}

impl CallPurpose {
    /// The name the observer is told: `stream`, `text` or `structured`.
    pub fn as_str(self) -> &'static str {
        match self {
            CallPurpose::Stream => "stream",
            CallPurpose::Text => "text",
            CallPurpose::Structured => "structured",
        }
    }
}

/// `UsageObservation`: one call's usage, as the server reported it and as
/// the core reads it.
///
/// `normalized` holds numbers only. A stream the loop cut while the model was
/// still writing is observed too, with `raw` empty, `normalized` the adapter's
/// estimate and `estimated` set. The estimate counts the reasoning the model
/// streamed in `output_tokens` and leaves `reasoning_tokens` at 0, so the
/// output total is right and only its split is unknown.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct UsageObservation {
    /// The endpoint's name.
    pub endpoint: String,
    /// The model the call named.
    pub model: String,
    /// What kind of call it was.
    pub purpose: CallPurpose,
    /// The server's `usage` object, as sent.
    pub raw: Map<String, Value>,
    /// The same usage read into the core's field names.
    pub normalized: Map<String, Value>,
    /// How long the call took, in seconds.
    pub duration_seconds: f64,
    /// The caller's observability context, when the request carried one.
    pub observability: Option<LLMObservabilityContext>,
    /// `normalized` is the adapter's estimate, not what the server reported.
    pub estimated: bool,
}

/// `FailureObservation`: one refused request.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FailureObservation {
    /// The endpoint's name.
    pub endpoint: String,
    /// The model the call named.
    pub model: String,
    /// The HTTP status of the refusal.
    pub status: i64,
    /// How the core classifies the refusal, when it does.
    pub failure: Option<ProviderFailure>,
    /// The error the call ends with.
    pub error: LlmError,
    /// The response body, as text.
    pub body: String,
    /// The response headers, names in lower case.
    pub headers: std::collections::BTreeMap<String, String>,
    /// The caller's observability context, when the request carried one.
    pub observability: Option<LLMObservabilityContext>,
}

/// The future of a callback whose error is not a [`PortError`].
pub type CallbackFuture<'a, T, E> = Pin<Box<dyn Interruptible<Output = Result<T, E>> + Send + 'a>>;

/// `UsageObserver`. An `Exception` it raises is logged, never raised again;
/// a cancellation or another `BaseException` passes through.
pub type UsageObserver =
    Arc<dyn Fn(Host, UsageObservation) -> PortFuture<'static, ()> + Send + Sync>;
/// `FailureObserver`. An `Exception` it raises is logged, never raised again;
/// a cancellation or another `BaseException` passes through.
pub type FailureObserver =
    Arc<dyn Fn(Host, FailureObservation) -> PortFuture<'static, ()> + Send + Sync>;

/// What a model's price says about one call (`ModelPricing.estimate` and
/// `ModelPricing.cost`): a price table of the core, or any object of the host
/// that answers the same two questions.
pub trait Price: Send + Sync {
    /// `estimate(prompt_tokens=, max_output_tokens=)`: the cost to reserve.
    fn estimate(
        &self,
        host: &Host,
        prompt_tokens: i64,
        max_output_tokens: i64,
    ) -> PortFuture<'static, f64>;
    /// `cost(usage)`: the cost of the usage the server reported.
    fn cost(&self, host: &Host, usage: &Map<String, Value>) -> PortFuture<'static, f64>;
}

impl Price for ModelPricing {
    fn estimate(
        &self,
        _: &Host,
        prompt_tokens: i64,
        max_output_tokens: i64,
    ) -> PortFuture<'static, f64> {
        ready(Ok(ModelPricing::estimate(
            self,
            prompt_tokens as f64,
            max_output_tokens as f64,
        )))
    }

    fn cost(&self, _: &Host, usage: &Map<String, Value>) -> PortFuture<'static, f64> {
        ready(Ok(self.cost_of(usage)))
    }
}

/// `PricingLookup`: the price of a model, if one is known. What it raises
/// propagates out of the call.
pub type PricingLookup =
    Arc<dyn Fn(&Host, &str) -> PortFuture<'static, Option<Arc<dyn Price>>> + Send + Sync>;

/// Why a spend admission did not reserve.
#[derive(Debug)]
#[non_exhaustive]
pub enum ReserveError {
    /// `SpendRefused`: the budget says no.
    Refused(SpendRefused),
    /// Any other exception: it propagates as it is.
    Failed(PortError),
}

impl From<PortError> for ReserveError {
    fn from(error: PortError) -> Self {
        ReserveError::Failed(error)
    }
}

impl IsCancelled for ReserveError {
    fn is_cancelled(&self) -> bool {
        matches!(self, ReserveError::Failed(error) if error.is_cancelled())
    }
}

/// `ISpendAdmission`: asked before every call and told how it ended.
pub trait SpendAdmission: Send + Sync {
    /// `await reserve(estimate)`: a reservation id, or `None` for a call that
    /// needs no accounting.
    fn reserve(
        &self,
        host: Host,
        estimate: SpendEstimate,
    ) -> CallbackFuture<'static, Option<String>, ReserveError>;
    /// `await settle(reservation, settlement)`.
    fn settle(
        &self,
        host: Host,
        reservation: String,
        settlement: SpendSettlement,
    ) -> PortFuture<'static, ()>;
    /// `await release(reservation, outcome=, detail=)`.
    fn release(
        &self,
        host: Host,
        reservation: String,
        outcome: SpendEnd,
        detail: String,
    ) -> PortFuture<'static, ()>;
}

/// What a provider is built with besides its endpoint.
#[derive(Clone, Default)]
pub struct ProviderOptions {
    /// Loads the bytes of an image a message refers to.
    pub image_loader: Option<ImageLoader>,
    /// Called with each call's usage.
    pub on_usage: Option<UsageObserver>,
    /// Called with each refused request.
    pub on_failure: Option<FailureObserver>,
    /// Reserves and settles a spend limit around each call.
    pub admission: Option<Arc<dyn SpendAdmission>>,
    /// Looks up the price of a model.
    pub pricing: Option<PricingLookup>,
    /// The host's HTTP client (`client=`); the provider's own otherwise.
    pub transport: Option<Arc<dyn crate::transport::Transport>>,
}

/// What a call ended with besides a value: the reference's `LLMError` (its
/// verdict attached), or what the host's code raised (a callback's exception
/// or a cancellation), which passes through the provider as it is.
#[derive(Debug, Clone)]
pub enum ProviderError {
    /// The call failed as the reference's `LLMError` says, its verdict attached.
    Llm(LlmError),
    /// Code of the host failed or was cancelled; the error passes through unchanged.
    Host(PortError),
}

impl From<LlmError> for ProviderError {
    fn from(error: LlmError) -> Self {
        ProviderError::Llm(error)
    }
}

impl From<PortError> for ProviderError {
    fn from(error: PortError) -> Self {
        ProviderError::Host(error)
    }
}

impl ProviderError {
    /// The `LlmError`, when the error is one.
    pub fn llm(&self) -> Option<&LlmError> {
        match self {
            ProviderError::Llm(error) => Some(error),
            ProviderError::Host(error) => llm_error_of(error),
        }
    }

    /// The error as the exception a port raises.
    pub fn into_port(self) -> PortError {
        match self {
            ProviderError::Llm(error) => llm_port_error(&error),
            ProviderError::Host(error) => error,
        }
    }

    /// Whether the call was cancelled.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, ProviderError::Host(error) if error.is_cancelled())
    }
}

impl IsCancelled for ProviderError {
    fn is_cancelled(&self) -> bool {
        ProviderError::is_cancelled(self)
    }
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderError::Llm(error) => f.write_str(&error.message),
            ProviderError::Host(error) => write!(f, "{error}"),
        }
    }
}

/// Why a provider could not be built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    #[error(transparent)]
    /// The endpoint spec was refused.
    Spec(#[from] SpecError),
    #[error(transparent)]
    /// The HTTP client could not be built.
    Client(#[from] crate::http::ClientError),
    #[error("{0}")]
    /// A header name or value is not valid.
    Header(String),
}

struct Inner {
    endpoint: EndpointSpec,
    client: reqwest::Client,
    options: ProviderOptions,
    counter: Option<TokenizeCounter>,
    constants: LoopConstants,
}

/// `OpenAICompatibleProvider`: streams `POST {base_url}/chat/completions`
/// into core [`ProviderDelta`] envelopes. Clones are the same provider.
#[derive(Clone)]
pub struct OpenAiCompatProvider {
    inner: Arc<Inner>,
}

impl OpenAiCompatProvider {
    /// The stream of `request`, without the port's witness. Each call that
    /// reads it takes the [`Host`] it runs in.
    pub fn stream(&self, request: LLMRequest) -> OpenAiStream {
        OpenAiStream::new(Arc::clone(&self.inner), request)
    }

    /// Builds a provider for `endpoint`, validating the spec and building the HTTP client (or taking the host's from `options`).
    pub fn new(endpoint: EndpointSpec, options: ProviderOptions) -> Result<Self, BuildError> {
        endpoint.validate()?;
        // A host that brings its own client (`client=`) is not subject to the
        // environment's proxy or the roots of this one: nothing is sent with it.
        let client = if options.transport.is_some() {
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .map_err(crate::http::ClientError::from)?
        } else {
            build_client(&endpoint)?
        };
        Self::with_client(endpoint, client, options)
    }

    /// A provider over a client of the caller's (`client=` of the reference).
    pub fn with_client(
        endpoint: EndpointSpec,
        client: reqwest::Client,
        options: ProviderOptions,
    ) -> Result<Self, BuildError> {
        endpoint.validate()?;
        let counter = match endpoint.tokenize {
            Some(dialect) => {
                let headers = request_header_map(&request_headers(&endpoint, None))
                    .map_err(BuildError::Header)?;
                Some(
                    TokenizeCounter::new(
                        client.clone(),
                        options.transport.clone(),
                        &endpoint.counting_root(),
                        dialect,
                        headers,
                        &endpoint.name,
                    )
                    .with_max_response_bytes(endpoint.http.max_response_bytes),
                )
            }
            None => None,
        };
        Ok(Self {
            inner: Arc::new(Inner {
                endpoint,
                client,
                options,
                counter,
                constants: LoopConstants::default(),
            }),
        })
    }

    /// The endpoint this provider talks to.
    pub fn endpoint(&self) -> &EndpointSpec {
        &self.inner.endpoint
    }

    /// `build_body`: the JSON body for `request`. The image loader, when
    /// there is one, runs in `host`.
    pub async fn build_body(
        &self,
        host: &Host,
        request: &LLMRequest,
        stream: bool,
    ) -> Result<Map<String, Value>, PortError> {
        self.inner.build_body(host, request, stream).await
    }

    /// `count_tokens`: the core's estimate; the loop re-anchors on the size
    /// the server reports.
    pub fn count_text_tokens(&self, text: &str) -> i64 {
        if text.is_empty() {
            0
        } else {
            self.inner.estimate(text).max(1)
        }
    }

    /// Whether an image loader was given (what `vision_support` reads).
    pub fn has_image_loader(&self) -> bool {
        self.inner.options.image_loader.is_some()
    }

    /// `request_headers`: the headers for `request` (`None` for a call
    /// outside one).
    pub fn request_headers(&self, request: Option<&LLMRequest>) -> Vec<(String, String)> {
        request_headers(&self.inner.endpoint, request)
    }

    /// `complete_text`, for a Rust caller (no host: its callbacks are Rust
    /// closures).
    pub async fn complete_text_async(
        &self,
        request: &LLMRequest,
    ) -> Result<LLMResponse, ProviderError> {
        self.complete_text_in(&Host::none(), request).await
    }

    /// `complete_text`, its callbacks run in `host`.
    pub async fn complete_text_in(
        &self,
        host: &Host,
        request: &LLMRequest,
    ) -> Result<LLMResponse, ProviderError> {
        let body = self.inner.build_body(host, request, false).await?;
        self.inner
            .complete(host, request, body, CallPurpose::Text)
            .await
    }

    /// `complete_structured`: a JSON completion; the object is validated here
    /// and returned as its JSON text.
    pub async fn complete_structured_async(
        &self,
        request: &LLMRequest,
        response_schema: &Map<String, Value>,
    ) -> Result<LLMResponse, ProviderError> {
        self.complete_structured_in(&Host::none(), request, response_schema)
            .await
    }

    /// `complete_structured`, its callbacks run in `host`.
    pub async fn complete_structured_in(
        &self,
        host: &Host,
        request: &LLMRequest,
        response_schema: &Map<String, Value>,
    ) -> Result<LLMResponse, ProviderError> {
        let inner = &self.inner;
        let mut body = inner.build_body(host, request, false).await?;
        if inner.endpoint.capabilities.json_schema_response {
            body.insert(
                "response_format".into(),
                json!({
                    "type": "json_schema",
                    "json_schema": {"name": "response", "schema": response_schema},
                }),
            );
        } else {
            body.insert("response_format".into(), json!({"type": "json_object"}));
        }
        let response = inner
            .complete(host, request, body, CallPurpose::Structured)
            .await?;
        // A reply the parser refuses (nesting too deep) holds no usable object.
        let candidates =
            structured_json_candidates(&PyStr::from(response.message.text())).unwrap_or_default();
        let Some(first) = candidates.into_iter().next() else {
            let truncated = response.stop_reason == StopReason::MaxTokens;
            let mut failure =
                ProviderFailure::new(R::FormatError, false, "the reply holds no JSON object");
            failure.should_fallback = true;
            return Err(LlmError::new(
                LlmErrorKind::Provider,
                format!(
                    "{}: the structured reply holds no JSON object{}",
                    inner.endpoint.name,
                    if truncated {
                        " (cut by the output cap)"
                    } else {
                        ""
                    }
                ),
                None,
                Some(failure),
            )
            .into());
        };
        let text = dumps(&PyValue::Dict(first), DumpOptions::default().utf8()).unwrap_or_default();
        let mut answer = response;
        answer.message = Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::Text(TextBlock::new(text))],
        );
        Ok(answer)
    }

    /// `count_request_tokens`: the exact prompt size from the endpoint's
    /// counting route, or `None`.
    pub async fn count_request_tokens_async(
        &self,
        request: &LLMRequest,
    ) -> Result<Option<i64>, ProviderError> {
        self.count_request_tokens_in(&Host::none(), request).await
    }

    /// `count_request_tokens`, its callbacks run in `host`.
    pub async fn count_request_tokens_in(
        &self,
        host: &Host,
        request: &LLMRequest,
    ) -> Result<Option<i64>, ProviderError> {
        let Some(counter) = self.inner.counter.as_ref().filter(|c| c.available()) else {
            return Ok(None);
        };
        let body = self.inner.build_body(host, request, false).await?;
        counter.count(host, &body).await
    }
}

/// `request_headers`.
pub fn request_headers(
    endpoint: &EndpointSpec,
    request: Option<&LLMRequest>,
) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> =
        vec![("content-type".into(), "application/json".into())];
    // A dict: a name is replaced only by the same spelling.
    let mut set =
        |name: String, value: String| match headers.iter_mut().find(|(known, _)| *known == name) {
            Some(slot) => *slot = (name, value),
            None => headers.push((name, value)),
        };
    if !endpoint.api_key.is_empty() {
        set(
            "authorization".into(),
            format!("Bearer {}", endpoint.api_key.expose()),
        );
    }
    for (name, value) in &endpoint.headers {
        set(name.clone(), value.clone());
    }
    let routing_key = request
        .and_then(|r| r.observability.as_ref())
        .and_then(LLMObservabilityContext::routing_key);
    // No fallback to a fixed value: one key shared by every caller would pin
    // them all to the same machine.
    if let (Some(header), Some(key)) = (
        endpoint
            .cache_key_header
            .as_deref()
            .filter(|h| !h.is_empty()),
        routing_key,
    ) {
        set(header.to_owned(), key.to_owned());
    }
    headers
}

impl Inner {
    fn estimate(&self, text: &str) -> i64 {
        estimate_tokens(text, &self.constants)
    }

    async fn build_body(
        &self,
        host: &Host,
        request: &LLMRequest,
        stream: bool,
    ) -> Result<Map<String, Value>, PortError> {
        let caps = &self.endpoint.capabilities;
        let extra = &request.extra;
        let thinking = extra
            .get("enable_thinking")
            .filter(|flag| !flag.is_null())
            .map(truthy);
        let effort = extra.get("reasoning_effort");
        let wire = messages_to_wire(
            &request.messages,
            caps,
            thinking,
            &self.endpoint.name,
            &request.model,
            host,
            self.options.image_loader.as_ref(),
        )
        .await?;
        let mut body: Map<String, Value> = self.endpoint.extra_body.clone();
        body.insert("model".into(), json!(request.model));
        body.insert(
            "messages".into(),
            Value::Array(wire.entries.iter().cloned().map(Value::Object).collect()),
        );
        body.insert(caps.max_tokens_field.clone(), json!(request.max_tokens));
        body.insert("stream".into(), json!(stream));
        // The core leaves the temperature unset unless a caller states one, so
        // the server's own generation config applies; a null on the wire is
        // not "unset" to every server, so the key is left out instead.
        if let Some(temperature) = self.endpoint.temperature.or(request.temperature) {
            body.insert("temperature".into(), json!(temperature));
        }
        if stream && caps.stream_usage {
            body.insert("stream_options".into(), json!({"include_usage": true}));
        }
        if !request.tools.is_empty() {
            body.insert(
                "tools".into(),
                Value::Array(tools_to_wire(&request.tools, caps)),
            );
            if let Some(choice) = tool_choice_for(extra, caps) {
                body.insert("tool_choice".into(), choice);
            }
        }
        if let Some(Value::Object(format)) = extra.get("response_format") {
            body.insert("response_format".into(), Value::Object(format.clone()));
        }
        let effort = effort.filter(|e| truthy(e)).map(py_str);
        apply_thinking(&mut body, caps, thinking, effort.as_deref());
        if caps.cache_control
            && let Some(breakpoints) = extra.get("cache_breakpoints").filter(|b| truthy(b))
            && let Some(Value::Array(messages)) = body.get_mut("messages")
        {
            let mut entries: Vec<Map<String, Value>> = messages
                .drain(..)
                .filter_map(|m| match m {
                    Value::Object(map) => Some(map),
                    _ => None,
                })
                .collect();
            apply_cache_control(&mut entries, breakpoints, &wire.index_map);
            *messages = entries.into_iter().map(Value::Object).collect();
        }
        let routing_key = request
            .observability
            .as_ref()
            .and_then(LLMObservabilityContext::routing_key);
        if let (Some(field), Some(key)) = (
            self.endpoint
                .cache_key_field
                .as_deref()
                .filter(|f| !f.is_empty()),
            routing_key,
        ) {
            body.insert(field.to_owned(), json!(key));
        }
        if caps.cache_prompt {
            body.insert("cache_prompt".into(), json!(true));
        }
        Ok(body)
    }

    fn headers_for(&self, request: &LLMRequest) -> Result<HeaderMap, LlmError> {
        request_header_map(&request_headers(&self.endpoint, Some(request))).map_err(|detail| {
            LlmError::new(
                LlmErrorKind::Provider,
                format!("{}: {detail}", self.endpoint.name),
                None,
                Some(ProviderFailure::new(R::FormatError, false, detail)),
            )
        })
    }

    /// `estimate_spend`.
    async fn estimate_spend(
        &self,
        host: &Host,
        request: &LLMRequest,
        body: &Map<String, Value>,
        purpose: CallPurpose,
    ) -> Result<SpendEstimate, PortError> {
        let empty = Value::Array(Vec::new());
        let falsy_to_empty = |value: Option<&Value>| match value {
            Some(v) if truthy(v) => v.clone(),
            _ => empty.clone(),
        };
        let counted = json_dumps(&Value::Array(vec![
            falsy_to_empty(body.get("messages")),
            falsy_to_empty(body.get("tools")),
        ]));
        let prompt_tokens = self.estimate(&counted);
        let pricing = match &self.options.pricing {
            Some(lookup) => host.call(lookup(host, &request.model)).await?,
            None => None,
        };
        let cost_usd = match pricing {
            Some(price) => Some(
                host.call(price.estimate(host, prompt_tokens, request.max_tokens))
                    .await?,
            ),
            None => None,
        };
        Ok(SpendEstimate {
            endpoint: self.endpoint.name.clone(),
            model: request.model.clone(),
            purpose: purpose.as_str().to_owned(),
            prompt_tokens,
            max_output_tokens: request.max_tokens,
            cost_usd,
            observability: request.observability.clone(),
        })
    }

    /// `_reserve`.
    async fn reserve(
        &self,
        host: &Host,
        request: &LLMRequest,
        body: &Map<String, Value>,
        purpose: CallPurpose,
    ) -> Result<Option<String>, ProviderError> {
        let Some(admission) = &self.options.admission else {
            return Ok(None);
        };
        let estimate = self.estimate_spend(host, request, body, purpose).await?;
        match host.call(admission.reserve(host.clone(), estimate)).await {
            Ok(reservation) => Ok(reservation),
            Err(ReserveError::Refused(refused)) => {
                let (message, failure) = budget_error(&self.endpoint.name, &refused);
                Err(LlmError::new(LlmErrorKind::Provider, message, None, Some(failure)).into())
            }
            Err(ReserveError::Failed(error)) => Err(error.into()),
        }
    }

    /// `_priced`: the usage with `cost_usd` from the price table, when the
    /// server reported none.
    async fn priced(
        &self,
        host: &Host,
        request: &LLMRequest,
        mut normalized: Map<String, Value>,
    ) -> Result<Map<String, Value>, PortError> {
        if normalized.contains_key("cost_usd") || !reported_counts(&normalized) {
            return Ok(normalized);
        }
        let Some(lookup) = &self.options.pricing else {
            return Ok(normalized);
        };
        if let Some(price) = host.call(lookup(host, &request.model)).await? {
            let cost = host.call(price.cost(host, &normalized)).await?;
            if let Some(cost) = serde_json::Number::from_f64(cost) {
                normalized.insert("cost_usd".into(), Value::Number(cost));
            }
        }
        Ok(normalized)
    }

    /// `_settle`. An `Exception` of the ledger is logged; a cancellation
    /// passes through.
    async fn settle(
        &self,
        host: &Host,
        reservation: Option<&str>,
        ended: &SpendState,
        counted: Counted<'_>,
        finish_reason: Option<&str>,
    ) -> Result<(), PortError> {
        let Counted {
            raw,
            normalized,
            estimated,
        } = counted;
        let (Some(reservation), Some(admission)) = (reservation, &self.options.admission) else {
            return Ok(());
        };
        ended.settled.store(true, Ordering::SeqCst);
        let settlement = SpendSettlement {
            usage: normalized.clone(),
            raw: raw.clone(),
            cost_usd: normalized.get("cost_usd").and_then(Value::as_f64),
            complete: !estimated && reported_counts(normalized),
            estimated,
            finish_reason: finish_reason.map(str::to_owned),
        };
        let call = admission.settle(host.clone(), reservation.to_owned(), settlement);
        match host.call(call).await {
            Err(error @ (PortError::Cancelled(_) | PortError::Base(_))) => Err(error),
            // The answer arrived and was paid for; a ledger that failed to
            // book it must not take the answer away from the run.
            Err(error) => {
                tracing::error!(target: LOGGER, exc = %error, "{}: the spend admission failed to settle {reservation}", self.endpoint.name);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    /// `_release_unsettled`.
    async fn release_unsettled(
        &self,
        host: &Host,
        reservation: Option<&str>,
        ended: &SpendState,
    ) -> Result<(), PortError> {
        let (Some(reservation), Some(admission)) = (reservation, &self.options.admission) else {
            return Ok(());
        };
        if ended.settled.load(Ordering::SeqCst) || ended.released.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let outcome = ended.outcome();
        let detail = if outcome == SpendEnd::Refused {
            "the server refused the request"
        } else {
            "the request ended without a usage report"
        };
        let call = admission.release(
            host.clone(),
            reservation.to_owned(),
            outcome,
            detail.to_owned(),
        );
        match host.call(call).await {
            Err(error @ (PortError::Cancelled(_) | PortError::Base(_))) => Err(error),
            // Runs while the call's own error or cancellation is in flight;
            // raising here would replace it.
            Err(error) => {
                tracing::error!(target: LOGGER, exc = %error, "{}: the spend admission failed to release {reservation}", self.endpoint.name);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    /// `_observe_usage`.
    async fn observe_usage(
        &self,
        host: &Host,
        request: &LLMRequest,
        purpose: CallPurpose,
        counted: Counted<'_>,
        started: Instant,
    ) -> Result<(), PortError> {
        let Counted {
            raw,
            normalized,
            estimated,
        } = counted;
        let Some(observer) = &self.options.on_usage else {
            return Ok(());
        };
        let observation = UsageObservation {
            endpoint: self.endpoint.name.clone(),
            model: request.model.clone(),
            purpose,
            raw: raw.clone(),
            normalized: normalized.clone(),
            duration_seconds: started.elapsed().as_secs_f64(),
            observability: request.observability.clone(),
            estimated,
        };
        match host.call(observer(host.clone(), observation)).await {
            Err(error @ (PortError::Cancelled(_) | PortError::Base(_))) => Err(error),
            // A ledger that failed to record must not fail the answer it recorded.
            Err(error) => {
                tracing::error!(target: LOGGER, exc = %error, "{}: the usage observer raised", self.endpoint.name);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    /// The limit a whole body with `status` is read to.
    /// What a host's client may read of a body (`HttpOptions`).
    fn read_limits(&self) -> ReadLimits {
        let http = &self.endpoint.http;
        ReadLimits::new(
            http.max_response_bytes,
            http.max_error_body_bytes,
            http.max_sse_event_bytes,
        )
    }

    fn body_limit(&self, status: i64) -> (BodyPart, usize) {
        if status >= 400 {
            (BodyPart::Refusal, self.endpoint.http.max_error_body_bytes)
        } else {
            (BodyPart::Response, self.endpoint.http.max_response_bytes)
        }
    }

    /// `_refused`: the error for a refusal, after the failure observer has
    /// heard it.
    async fn refused(
        &self,
        host: &Host,
        request: &LLMRequest,
        body: &Map<String, Value>,
        status: i64,
        text: &str,
        headers: &std::collections::BTreeMap<String, String>,
    ) -> ProviderError {
        let constrained = body
            .get("tool_choice")
            .is_some_and(|choice| !choice.is_null() && choice != "auto" && choice != "none")
            || body.get("response_format").is_some_and(truthy);
        let error = error_for_response(&self.endpoint.name, status, text, headers, constrained);
        if status == 400 {
            // The message shape, not its content, so a refused request can be
            // read from the log without the conversation in it.
            tracing::warn!(
                target: LOGGER,
                "{} refused a request ({}); message shape: {}",
                self.endpoint.name,
                head(&read_error_body(text).message, 200),
                message_shape(body.get("messages"))
            );
        }
        if let Some(observer) = &self.options.on_failure {
            let observation = FailureObservation {
                endpoint: self.endpoint.name.clone(),
                model: request.model.clone(),
                status,
                failure: error
                    .classified
                    .clone()
                    .or_else(|| Some(classify_failure(status, text, headers, constrained))),
                error: error.clone(),
                body: head(text, OBSERVED_BODY_CHARS).to_owned(),
                headers: headers
                    .iter()
                    .filter(|(name, _)| KEPT_HEADERS.contains(&name.to_lowercase().as_str()))
                    .map(|(name, value)| (name.to_lowercase(), value.clone()))
                    .collect(),
                observability: request.observability.clone(),
            };
            match host.call(observer(host.clone(), observation)).await {
                Err(error @ (PortError::Cancelled(_) | PortError::Base(_))) => {
                    return ProviderError::Host(error);
                }
                // Observing is a side effect; the refusal stays the caller's error.
                Err(error) => {
                    tracing::error!(target: LOGGER, exc = %error, "{}: the failure observer raised", self.endpoint.name);
                }
                Ok(()) => {}
            }
        }
        ProviderError::Llm(error)
    }

    /// `_complete`.
    async fn complete(
        self: &Arc<Self>,
        host: &Host,
        request: &LLMRequest,
        body: Map<String, Value>,
        purpose: CallPurpose,
    ) -> Result<LLMResponse, ProviderError> {
        let reservation = self.reserve(host, request, &body, purpose).await?;
        let ended = Arc::new(SpendState::default());
        // The release must run on every way out, a dropped future included:
        // the guard releases from a task when this future is dropped.
        let mut guard = ReleaseGuard::new(self, host, reservation.clone(), &ended);
        let result = self
            .complete_admitted(
                host,
                request,
                &body,
                purpose,
                &ended,
                reservation.as_deref(),
            )
            .await;
        guard.disarm();
        // `finally`: runs after a cancellation too, and what it raises (a
        // cancellation of its own) replaces the call's outcome.
        self.release_unsettled(host, reservation.as_deref(), &ended)
            .await?;
        result
    }

    async fn complete_admitted(
        &self,
        host: &Host,
        request: &LLMRequest,
        body: &Map<String, Value>,
        purpose: CallPurpose,
        ended: &SpendState,
        reservation: Option<&str>,
    ) -> Result<LLMResponse, ProviderError> {
        let started = Instant::now();
        let payload =
            Bytes::from(protocore::json_utils::marker::document_to_vec(body).unwrap_or_default());
        let headers = self.headers_for(request)?;
        let (status, headers, bytes) = if let Some(transport) = &self.options.transport {
            let pairs = request_headers(&self.endpoint, Some(request));
            let url = self.endpoint.url("/chat/completions");
            let posted = host
                .call(transport.post(host, &url, payload, &pairs, self.read_limits()))
                .await
                .map_err(|error| {
                    crate::transport::host_transport_error(&self.endpoint.name, error)
                })?;
            let status = i64::from(posted.status);
            let (part, limit) = self.body_limit(status);
            let body = match posted.body {
                HostBody::Read(body) if body.len() <= limit => body,
                // A refusal is classified by its head (the helper keeps it).
                HostBody::Read(body) if part == BodyPart::Refusal => body.slice(..limit),
                // The client stopped at the limit, or (a client that reads
                // past it) the body is refused now.
                _ => return Err(too_large(&self.endpoint.name, part, limit).into()),
            };
            (status, joined_headers(&posted.headers), body)
        } else {
            let reply = host
                .guarded(async {
                    let response = with_headers(
                        self.client.post(self.endpoint.url("/chat/completions")),
                        &headers,
                    )
                    .body(payload)
                    .send()
                    .await
                    .map_err(|error| (BodyError::Http(error), BodyPart::Response, 0))?;
                    let status = i64::from(response.status().as_u16());
                    let headers = header_map(response.headers());
                    let (part, limit) = self.body_limit(status);
                    let bytes = if part == BodyPart::Refusal {
                        // A refusal is read to its head and classified by it.
                        read_head(response, limit)
                            .await
                            .map_err(|error| (BodyError::Http(error), part, limit))?
                    } else {
                        read_limited(response, limit)
                            .await
                            .map_err(|error| (error, part, limit))?
                    };
                    Ok::<_, (BodyError, BodyPart, usize)>((status, headers, bytes))
                })
                .await?;
            let (status, headers, bytes) = reply.map_err(|(error, part, limit)| match error {
                BodyError::Http(error) => transport_error(&self.endpoint.name, &error),
                BodyError::TooLarge => too_large(&self.endpoint.name, part, limit),
            })?;
            (status, headers, bytes)
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if status >= 400 {
            ended.refused.store(true, Ordering::SeqCst);
            return Err(self
                .refused(host, request, body, status, &text, &headers)
                .await);
        }
        let Some(data) = json_loads(&text) else {
            return Err(LlmError::new(
                LlmErrorKind::Provider,
                format!("{}: the reply is not JSON", self.endpoint.name),
                None,
                Some(ProviderFailure::new(R::ServerError, true, head(&text, 300))),
            )
            .into());
        };
        let data = match data {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        if let Some(error) = data.get("error").filter(|e| truthy(e))
            && !data.get("choices").is_some_and(truthy)
        {
            let wrapped = json_dumps(&json!({ "error": error }));
            return Err(self
                .refused(
                    host,
                    request,
                    body,
                    stream_error_status(error),
                    &wrapped,
                    &Default::default(),
                )
                .await);
        }
        let choice = data
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|c| c.first())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let message = choice
            .get("message")
            .filter(|m| truthy(m))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let raw_usage = match data.get("usage") {
            Some(Value::Object(usage)) => usage.clone(),
            _ => Map::new(),
        };
        let normalized = self
            .priced(
                host,
                request,
                normalize_usage(&raw_usage)
                    .map_err(|e| usage_out_of_range(&self.endpoint.name, &e))?,
            )
            .await?;
        self.observe_usage(
            host,
            request,
            purpose,
            Counted::reported(&raw_usage, &normalized),
            started,
        )
        .await?;
        self.settle(
            host,
            reservation,
            ended,
            Counted::reported(&raw_usage, &normalized),
            None,
        )
        .await?;
        let finish = choice.get("finish_reason");
        let count = |key: &str| normalized.get(key).and_then(Value::as_i64).unwrap_or(0);
        Ok(LLMResponse {
            message: Message::new(
                MessageRole::Assistant,
                vec![ContentBlock::Text(TextBlock::new(message_text(&message)))],
            ),
            stop_reason: if finish == Some(&json!("length")) {
                StopReason::MaxTokens
            } else {
                StopReason::EndTurn
            },
            usage: LLMResponseUsage {
                input_tokens: count("input_tokens"),
                output_tokens: count("output_tokens"),
                cache_read_tokens: count("cache_read_tokens"),
                cache_read_input_tokens: Some(count("cache_read_input_tokens")),
                cache_creation_input_tokens: Some(count("cache_creation_input_tokens")),
                cached_tokens: Some(count("cache_read_tokens")),
                response_cost_usd: normalized.get("cost_usd").and_then(Value::as_f64),
            },
        })
    }
}

/// A call's usage as it is observed and settled: as the server reported it
/// (`raw`) and as the core reads it (`normalized`), and whether `normalized`
/// is the adapter's estimate, made for a stream the loop cut before the
/// server reported any.
#[derive(Clone, Copy)]
struct Counted<'a> {
    raw: &'a Map<String, Value>,
    normalized: &'a Map<String, Value>,
    estimated: bool,
}

impl<'a> Counted<'a> {
    /// What the server reported.
    fn reported(raw: &'a Map<String, Value>, normalized: &'a Map<String, Value>) -> Self {
        Self {
            raw,
            normalized,
            estimated: false,
        }
    }
}

/// How one admitted call is ending: settled, or which way it failed. Shared
/// with the guard that releases from a task when a call is dropped.
#[derive(Debug, Default)]
struct SpendState {
    settled: AtomicBool,
    refused: AtomicBool,
    /// The reservation was handed back (or is being); once.
    released: AtomicBool,
    /// The call's usage went to the observer (and the settlement), as
    /// reported or, for a stream the loop cut before the server reported it,
    /// as estimated.
    reported: AtomicBool,
}

impl SpendState {
    fn outcome(&self) -> SpendEnd {
        if self.refused.load(Ordering::SeqCst) {
            SpendEnd::Refused
        } else {
            SpendEnd::Interrupted
        }
    }
}

/// Releases a reservation from a task when the future that holds it is
/// dropped before it ended: a cancelled call must not leak its reservation.
struct ReleaseGuard {
    inner: Arc<Inner>,
    reservation: Option<String>,
    ended: Arc<SpendState>,
    /// The call's own host, detached: the release of a dropped call is made
    /// through the drive the call belongs to.
    host: Host,
    runtime: Option<tokio::runtime::Handle>,
}

impl ReleaseGuard {
    fn new(
        inner: &Arc<Inner>,
        host: &Host,
        reservation: Option<String>,
        ended: &Arc<SpendState>,
    ) -> Self {
        Self {
            inner: Arc::clone(inner),
            reservation,
            ended: Arc::clone(ended),
            host: host.detached(),
            runtime: tokio::runtime::Handle::try_current().ok(),
        }
    }

    /// The call released by itself.
    fn disarm(&mut self) {
        self.reservation = None;
    }
}

impl Drop for ReleaseGuard {
    fn drop(&mut self) {
        let Some(reservation) = self.reservation.take() else {
            return;
        };
        if self.inner.options.admission.is_none() || self.ended.settled.load(Ordering::SeqCst) {
            return;
        }
        let Some(handle) = self
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return;
        };
        let inner = Arc::clone(&self.inner);
        let ended = Arc::clone(&self.ended);
        let host = self.host.clone();
        handle.spawn(async move {
            let _ = inner
                .release_unsettled(&host, Some(&reservation), &ended)
                .await;
        });
    }
}

/// `_reported_counts`: whether the server reported any token count.
/// A usage count past what the engine counts: the provider's error a reply
/// it cannot read is (`ProviderFailure(server_error)`, as a reply that is not
/// JSON), never a panic of the sum after it.
fn usage_out_of_range(
    endpoint_name: &str,
    error: &crate::stream::UsageOutOfRange,
) -> ProviderError {
    LlmError::new(
        LlmErrorKind::Provider,
        format!("{endpoint_name}: {error}"),
        None,
        Some(ProviderFailure::new(
            R::ServerError,
            true,
            error.to_string(),
        )),
    )
    .into()
}

fn reported_counts(normalized: &Map<String, Value>) -> bool {
    ["input_tokens", "output_tokens"]
        .iter()
        .any(|key| normalized.get(*key).is_some_and(truthy))
}

/// `_message_text`.
fn message_text(message: &Value) -> String {
    let Value::Object(map) = message else {
        return String::new();
    };
    match map.get("content") {
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(Value::as_object)
            .map(|part| match part.get("text") {
                Some(Value::String(text)) => text.clone(),
                None => String::new(),
                Some(other) => py_str(other),
            })
            .collect(),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// `_message_shape`: one token per wire message.
fn message_shape(messages: Option<&Value>) -> String {
    let Some(Value::Array(messages)) = messages else {
        return String::new();
    };
    let mut parts = Vec::new();
    for message in messages {
        let role = message
            .get("role")
            .filter(|r| truthy(r))
            .map_or_else(|| "?".to_owned(), py_str);
        let mut token: String = role.chars().next().map(String::from).unwrap_or_default();
        if role == "assistant" {
            let has = |key: &str| message.get(key).is_some_and(truthy);
            if has("content") {
                token.push('t');
            }
            if has("tool_calls") {
                token.push('c');
            }
            if has("reasoning_content") {
                token.push('r');
            }
            if has("reasoning_details") {
                token.push('e');
            }
        }
        parts.push(token);
    }
    parts.join(" ")
}

// The stream -----------------------------------------------------------------

enum Phase {
    /// Nothing has happened: `stream_with_tools` is an async generator.
    Fresh,
    /// Sending, waiting for the first line of the answer.
    Opening {
        silent: i64,
    },
    /// Reading events from the open response.
    Reading,
    /// The body is over: stops, usage and finish are next.
    Tail,
    Settling,
    Done,
}

/// A response read natively: the body and the lines read from it so far.
struct NativeBody {
    response: reqwest::Response,
    lines: BodyLines,
    pending: VecDeque<String>,
    eof: bool,
}

/// Where the lines of a response come from. The native body is boxed: one
/// allocation per response opened keeps every variant small.
enum Source {
    Native(Box<NativeBody>),
    Host(Box<dyn crate::transport::Opened>),
    /// Closed, or its body taken.
    Closed,
}

struct Reading {
    source: Source,
    sse: SseDecoder,
    /// The line the first-byte wait already read from a host response.
    first: Option<String>,
    /// The body limits of the endpoint (`HttpOptions`).
    limits: BodyLimits,
}

/// What [`Reading`] holds a body to.
#[derive(Clone, Copy)]
struct BodyLimits {
    event: usize,
    refusal: usize,
    drain: Duration,
}

impl BodyLimits {
    fn of(http: &crate::spec::HttpOptions) -> Self {
        Self {
            event: http.max_sse_event_bytes,
            refusal: http.max_error_body_bytes,
            drain: Duration::from_millis(http.drain_after_done_ms),
        }
    }
}

impl Reading {
    fn native(response: reqwest::Response, limits: BodyLimits) -> Self {
        Self {
            source: Source::Native(Box::new(NativeBody {
                response,
                lines: BodyLines::default(),
                pending: VecDeque::new(),
                eof: false,
            })),
            sse: SseDecoder::default(),
            first: None,
            limits,
        }
    }

    fn host(opened: Box<dyn crate::transport::Opened>, limits: BodyLimits) -> Self {
        Self {
            source: Source::Host(opened),
            sse: SseDecoder::default(),
            first: None,
            limits,
        }
    }

    /// The first line of a native response, whatever it is; a body that
    /// ended empty is read as such later.
    async fn prime(&mut self) -> Result<(), reqwest::Error> {
        let Source::Native(body) = &mut self.source else {
            return Ok(());
        };
        let NativeBody {
            response,
            lines,
            pending,
            eof,
        } = &mut **body;
        if pending.is_empty() && !*eof {
            loop {
                match response.chunk().await? {
                    Some(chunk) => pending.extend(lines.push(&chunk)),
                    None => {
                        *eof = true;
                        pending.extend(lines.finish());
                    }
                }
                // An unfinished first line past the event's limit is left
                // to the next read, which refuses it.
                if !pending.is_empty() || *eof || lines.buffered_len() > self.limits.event {
                    break;
                }
            }
        }
        Ok(())
    }

    fn status(&self) -> i64 {
        match &self.source {
            Source::Native(body) => i64::from(body.response.status().as_u16()),
            Source::Host(opened) => i64::from(opened.status()),
            Source::Closed => 0,
        }
    }

    fn headers(&self) -> std::collections::BTreeMap<String, String> {
        match &self.source {
            Source::Native(body) => header_map(body.response.headers()),
            Source::Host(opened) => joined_headers(&opened.headers()),
            Source::Closed => Default::default(),
        }
    }

    /// The next line of the body; `None` when it is over.
    async fn next_line(
        &mut self,
        host: &Host,
        name: &str,
    ) -> Result<Option<String>, ProviderError> {
        match &mut self.source {
            Source::Native(body) => loop {
                let NativeBody {
                    response,
                    lines,
                    pending,
                    eof,
                } = &mut **body;
                if let Some(line) = pending.pop_front() {
                    return Ok(Some(line));
                }
                if *eof {
                    return Ok(None);
                }
                match host
                    .guarded(response.chunk())
                    .await?
                    .map_err(|error| transport_error(name, &error))?
                {
                    Some(chunk) => {
                        pending.extend(lines.push(&chunk));
                        // An unfinished line held past the event's limit is
                        // never read to its end.
                        if lines.buffered_len() > self.limits.event {
                            return Err(too_large(name, BodyPart::Event, self.limits.event).into());
                        }
                    }
                    None => {
                        *eof = true;
                        pending.extend(lines.finish());
                    }
                }
            },
            Source::Host(opened) => {
                if let Some(line) = self.first.take() {
                    return Ok(Some(line));
                }
                match host
                    .call(opened.line(host))
                    .await
                    .map_err(|error| crate::transport::host_transport_error(name, error))?
                {
                    HostLine::Line(line) if line.len() <= self.limits.event => Ok(Some(line)),
                    HostLine::End => Ok(None),
                    _ => Err(too_large(name, BodyPart::Event, self.limits.event).into()),
                }
            }
            Source::Closed => Ok(None),
        }
    }

    /// The rest of the body (`aread`), for a refusal; the response is closed
    /// by [`Reading::close`], after the refusal was observed.
    async fn read_all(&mut self, host: &Host, name: &str) -> Result<Bytes, ProviderError> {
        match &mut self.source {
            Source::Native(_) => {
                let Source::Native(body) = std::mem::replace(&mut self.source, Source::Closed)
                else {
                    unreachable!("a native response")
                };
                let limit = self.limits.refusal;
                Ok(host
                    .guarded(read_head(body.response, limit))
                    .await?
                    .map_err(|error| transport_error(name, &error))?)
            }
            Source::Host(opened) => {
                let body = match host
                    .call(opened.read(host))
                    .await
                    .map_err(|error| crate::transport::host_transport_error(name, error))?
                {
                    // A refusal is classified by its head.
                    HostBody::Read(body) if body.len() > self.limits.refusal => {
                        body.slice(..self.limits.refusal)
                    }
                    HostBody::Read(body) => body,
                    _ => return Err(too_large(name, BodyPart::Refusal, self.limits.refusal).into()),
                };
                Ok(body)
            }
            Source::Closed => Ok(Bytes::new()),
        }
    }

    /// The stream is over at `[DONE]`; the body may not be. A native body is
    /// read to its end on `runtime`, so that its connection goes back to the
    /// pool: hyper keeps a connection whose body was dropped only when the
    /// rest of it is already there, and a server sends the end of the body
    /// after `[DONE]`, often in a write of its own. The stream does not wait
    /// for it: a server that holds the body open after `[DONE]` ends the
    /// stream there all the same. A host response is closed.
    async fn finish_after_done(
        mut self,
        host: &Host,
        runtime: Option<tokio::runtime::Handle>,
    ) -> Result<(), PortError> {
        match std::mem::replace(&mut self.source, Source::Closed) {
            Source::Native(body) if !body.eof => {
                if let Some(runtime) =
                    runtime.or_else(|| tokio::runtime::Handle::try_current().ok())
                {
                    runtime.spawn(drain_body(body.response, self.limits.drain));
                }
                Ok(())
            }
            source => {
                self.source = source;
                self.close(host).await
            }
        }
    }

    /// `await response.aclose()`: a native response closes with its drop.
    async fn close(&mut self, host: &Host) -> Result<(), PortError> {
        match std::mem::replace(&mut self.source, Source::Closed) {
            Source::Host(opened) => host.call(opened.close(host)).await,
            _ => Ok(()),
        }
    }
}

/// How much a body may still carry after `[DONE]` and be read to its end for
/// its connection; past it the response is dropped and the connection closed.
const DRAINED_AFTER_DONE_BYTES: usize = 64 * 1024;

/// Read what is left of a body after `[DONE]` and drop it at its end: the
/// connection is then idle and goes back to the pool. An error, or more than
/// [`DRAINED_AFTER_DONE_BYTES`], drops it on the way, which closes the
/// connection, and so does a body still open after `within`
/// (`HttpOptions::drain_after_done_ms`), however slowly it trickles.
async fn drain_body(mut response: reqwest::Response, within: Duration) {
    let drain = async move {
        let mut left = DRAINED_AFTER_DONE_BYTES;
        while let Ok(Some(chunk)) = response.chunk().await {
            let Some(rest) = left.checked_sub(chunk.len()) else {
                return;
            };
            left = rest;
        }
    };
    let _ = tokio::time::timeout(within, drain).await;
}

/// The headers of a host response as the reference reads them: names in lower
/// case, the values of a repeated one joined with `, `.
fn joined_headers(pairs: &[(String, String)]) -> std::collections::BTreeMap<String, String> {
    let mut out: std::collections::BTreeMap<String, String> = Default::default();
    for (name, value) in pairs {
        out.entry(name.to_ascii_lowercase())
            .and_modify(|joined| {
                joined.push_str(", ");
                joined.push_str(value);
            })
            .or_insert_with(|| value.clone());
    }
    out
}

/// The stream `stream_with_tools` returns: lazy, as the reference's async
/// generator is - nothing happens before the first item is asked for.
pub struct OpenAiStream {
    inner: Arc<Inner>,
    request: LLMRequest,
    phase: Phase,
    queue: VecDeque<StreamItem>,
    body: Map<String, Value>,
    payload: Bytes,
    reservation: Option<String>,
    ended: Arc<SpendState>,
    assembler: StreamAssembler,
    reading: Option<Reading>,
    ended_cleanly: bool,
    started: Instant,
    /// The host of the last call made on the stream, detached: a stream
    /// dropped without `aclose` releases its reservation through the drive of
    /// that call, so a callback of the host runs where the host runs it.
    host: Host,
    /// The runtime the stream was driven on: a stream is dropped from any
    /// thread, the host's among them.
    runtime: Option<tokio::runtime::Handle>,
}

impl OpenAiStream {
    fn new(inner: Arc<Inner>, request: LLMRequest) -> Self {
        let caps = &inner.endpoint.capabilities;
        let assembler = StreamAssembler::new(AssemblerOptions {
            repair_partial_arguments: caps.repair_partial_arguments,
            keep_reasoning_details: caps.replay_reasoning_details,
            text_tool_calls: caps.text_tool_calls.clone(),
            close_finished_calls_after: request.close_finished_tool_calls_after,
        });
        Self {
            inner,
            request,
            phase: Phase::Fresh,
            queue: VecDeque::new(),
            body: Map::new(),
            payload: Bytes::new(),
            reservation: None,
            ended: Arc::new(SpendState::default()),
            assembler,
            reading: None,
            ended_cleanly: false,
            started: Instant::now(),
            host: Host::none(),
            runtime: None,
        }
    }

    /// Remember who is driving the stream, for a release that nobody awaits.
    fn attend(&mut self, host: &Host) {
        self.host = host.detached();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            self.runtime = Some(handle);
        }
    }

    fn delta(&mut self, delta: ProviderDelta) {
        self.queue.push_back(StreamItem::Delta(delta));
    }

    /// The generator ended with an exception: the `finally` of
    /// `stream_with_tools` releases what was not settled.
    async fn fail(&mut self, host: &Host, error: ProviderError) -> PortError {
        self.phase = Phase::Done;
        if let Err(replaced) = self.end_reading(host).await {
            let _ = self.release(host).await;
            return replaced;
        }
        match self.release(host).await {
            // What the `finally` raises replaces the error in flight.
            Err(replaced) => replaced,
            Ok(()) => error.into_port(),
        }
    }

    /// `finally: await response.aclose()` of the body loop.
    async fn end_reading(&mut self, host: &Host) -> Result<(), PortError> {
        match self.reading.take() {
            Some(mut reading) => reading.close(host).await,
            None => Ok(()),
        }
    }

    async fn release(&mut self, host: &Host) -> Result<(), PortError> {
        let reservation = self.reservation.take();
        self.inner
            .release_unsettled(host, reservation.as_deref(), &self.ended)
            .await
    }

    async fn step(&mut self, host: &Host) -> Result<(), ProviderError> {
        match self.phase {
            Phase::Fresh => {
                self.started = Instant::now();
                self.body = self.inner.build_body(host, &self.request, true).await?;
                self.payload = Bytes::from(
                    protocore::json_utils::marker::document_to_vec(&self.body).unwrap_or_default(),
                );
                self.reservation = self
                    .inner
                    .reserve(host, &self.request, &self.body, CallPurpose::Stream)
                    .await?;
                self.phase = Phase::Opening { silent: 0 };
            }
            Phase::Opening { silent } => self.open(host, silent).await?,
            Phase::Reading => self.read_event(host).await?,
            Phase::Tail => {
                if !self.ended_cleanly && self.assembler.finish_reason.is_none() {
                    // The body ended with neither `[DONE]` nor a finish reason:
                    // the connection dropped mid-answer. Neither a stop nor a
                    // call is said: the round is retried.
                    return Err(LlmError::new(
                        LlmErrorKind::Provider,
                        format!(
                            "{}: the stream ended before the response did",
                            self.inner.endpoint.name
                        ),
                        None,
                        Some(ProviderFailure::new(
                            R::Connection,
                            true,
                            "stream closed before the response was complete",
                        )),
                    )
                    .into());
                }
                for delta in self.assembler.close() {
                    self.delta(delta);
                }
                self.phase = Phase::Settling;
            }
            Phase::Settling => {
                let raw = self.assembler.usage.clone().unwrap_or_default();
                let normalized = self
                    .inner
                    .priced(
                        host,
                        &self.request,
                        normalize_usage(&raw)
                            .map_err(|e| usage_out_of_range(&self.inner.endpoint.name, &e))?,
                    )
                    .await?;
                self.ended.reported.store(true, Ordering::SeqCst);
                self.inner
                    .observe_usage(
                        host,
                        &self.request,
                        CallPurpose::Stream,
                        Counted::reported(&raw, &normalized),
                        self.started,
                    )
                    .await?;
                // Settled before the usage is yielded: the loop may stop
                // reading at `finish`, and a settlement placed after the last
                // yield would then never run.
                let reservation = self.reservation.clone();
                self.inner
                    .settle(
                        host,
                        reservation.as_deref(),
                        &self.ended,
                        Counted::reported(&raw, &normalized),
                        None,
                    )
                    .await?;
                let mut usage = ProviderDelta::new(ProviderDeltaKind::Usage);
                usage.usage = Some(normalized.clone());
                self.delta(usage);
                let kept = (!self.assembler.reasoning_details.is_empty()).then(|| {
                    vec![reasoning_envelope(
                        &self.inner.endpoint.name,
                        &self.request.model,
                        &self.assembler.reasoning_details,
                        normalized
                            .get("reasoning_tokens")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                    )]
                });
                let mut finish = ProviderDelta::new(ProviderDeltaKind::Finish);
                finish.finish_reason = Some(map_finish(Some(&self.assembler.resolved_finish())));
                finish.reasoning_items = kept;
                self.delta(finish);
                self.phase = Phase::Done;
                self.release(host).await?;
            }
            Phase::Done => {}
        }
        Ok(())
    }

    /// `_open_stream`: send the request and wait for its first line back.
    /// One deadline covers the response headers and the first line of the
    /// body together, because a server that answers its headers at once and
    /// then says nothing is as stuck as one that never answers. Any line
    /// counts, an SSE comment or an empty one included. Abandoning such a
    /// request and sending the same one again is safe because nothing came
    /// back. A refusal (status 400 and up) is an answer, so its body is read
    /// with no deadline and it is never resent.
    async fn open(&mut self, host: &Host, silent: i64) -> Result<(), ProviderError> {
        let inner = Arc::clone(&self.inner);
        let name = &inner.endpoint.name;
        let timeout = inner.endpoint.first_byte_timeout_seconds;
        let headers = inner.headers_for(&self.request)?;
        let began = Instant::now();
        let mut answered_at: Option<Instant> = None;
        let outcome: Option<Result<Reading, ProviderError>> = if let Some(transport) =
            inner.options.transport.clone()
        {
            // A timeout past what an `Instant` holds is no deadline.
            let deadline = (timeout > 0.0)
                .then(|| {
                    tokio::time::Instant::now()
                        .checked_add(Duration::try_from_secs_f64(timeout).unwrap_or(Duration::MAX))
                })
                .flatten();
            let pairs = request_headers(&inner.endpoint, Some(&self.request));
            let url = inner.endpoint.url("/chat/completions");
            match host
                .call_until(
                    transport.open(
                        host,
                        &url,
                        self.payload.clone(),
                        &pairs,
                        inner.read_limits(),
                    ),
                    deadline,
                )
                .await
            {
                Waited::Expired => None,
                Waited::Done(Err(error)) => {
                    Some(Err(crate::transport::host_transport_error(name, error)))
                }
                Waited::Done(Ok(opened)) => {
                    answered_at = Some(Instant::now());
                    let mut reading = Reading::host(opened, BodyLimits::of(&inner.endpoint.http));
                    if reading.status() >= 400 {
                        Some(Ok(reading))
                    } else {
                        let Source::Host(opened) = &reading.source else {
                            unreachable!("a host response")
                        };
                        match host.call_until(opened.line(host), deadline).await {
                            Waited::Done(Ok(HostLine::Line(first)))
                                if first.len() <= reading.limits.event =>
                            {
                                reading.first = Some(first);
                                Some(Ok(reading))
                            }
                            Waited::Done(Ok(HostLine::End)) => Some(Ok(reading)),
                            Waited::Done(Ok(_)) => {
                                let limit = reading.limits.event;
                                reading.close(host).await?;
                                Some(Err(too_large(name, BodyPart::Event, limit).into()))
                            }
                            waited => {
                                // `except BaseException: await response.aclose()`.
                                reading.close(host).await?;
                                match waited {
                                    Waited::Done(Err(error)) => Some(Err(
                                        crate::transport::host_transport_error(name, error),
                                    )),
                                    _ => None,
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let attempt = async {
                let response = with_headers(
                    inner.client.post(inner.endpoint.url("/chat/completions")),
                    &headers,
                )
                .body(self.payload.clone())
                .send()
                .await?;
                answered_at = Some(Instant::now());
                let mut reading = Reading::native(response, BodyLimits::of(&inner.endpoint.http));
                if reading.status() < 400 {
                    reading.prime().await?;
                }
                Ok::<_, reqwest::Error>(reading)
            };
            if timeout > 0.0 {
                host.guarded(tokio::time::timeout(
                    Duration::try_from_secs_f64(timeout).unwrap_or(Duration::MAX),
                    attempt,
                ))
                .await?
                .ok()
                .map(|r| r.map_err(|error| transport_error(name, &error).into()))
            } else {
                Some(
                    host.guarded(attempt)
                        .await?
                        .map_err(|error| transport_error(name, &error).into()),
                )
            }
        };
        let Some(outcome) = outcome else {
            let heard = match answered_at {
                None => "no headers".to_owned(),
                Some(at) => format!(
                    "headers after {:.1}s",
                    at.duration_since(began).as_secs_f64()
                ),
            };
            tracing::warn!(
                target: LOGGER,
                "{name}: no byte of the {} response within {timeout}s ({heard}); sending the identical request again ({} of {})",
                self.request.model,
                silent + 1,
                inner.endpoint.first_byte_retries
            );
            let silent = silent + 1;
            if silent > inner.endpoint.first_byte_retries {
                return Err(LlmError::new(
                    LlmErrorKind::Timeout,
                    format!(
                        "{name}: no response byte within {timeout}s on {silent} identical attempt(s)"
                    ),
                    None,
                    Some(ProviderFailure::new(
                        R::Timeout,
                        true,
                        "no response byte in time",
                    )),
                )
                .into());
            }
            // Said before the next attempt waits its own window: the core's
            // idle watchdog counts from the last delta.
            self.delta(ProviderDelta::new(ProviderDeltaKind::Progress));
            self.phase = Phase::Opening { silent };
            return Ok(());
        };
        let reading = outcome?;
        if silent > 0 {
            tracing::warn!(
                target: LOGGER,
                "{name}: the resent {} request answered after {:.1}s",
                self.request.model,
                began.elapsed().as_secs_f64()
            );
        }
        let mut reading = reading;
        let status = reading.status();
        if status >= 400 {
            let headers = reading.headers();
            let read = reading.read_all(host, name).await;
            let refusal = match read {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    self.ended.refused.store(true, Ordering::SeqCst);
                    inner
                        .refused(host, &self.request, &self.body, status, &text, &headers)
                        .await
                }
                Err(error) => error,
            };
            // `finally: await response.aclose()`.
            reading.close(host).await?;
            return Err(refusal);
        }
        self.reading = Some(reading);
        self.phase = Phase::Reading;
        Ok(())
    }

    /// One event of the body: `sse_events` and the `async for data` of
    /// `_stream`.
    async fn read_event(&mut self, host: &Host) -> Result<(), ProviderError> {
        let inner = Arc::clone(&self.inner);
        let name = &inner.endpoint.name;
        let Some(reading) = self.reading.as_mut() else {
            self.phase = Phase::Tail;
            return Ok(());
        };
        let item = loop {
            match reading.next_line(host, name).await? {
                Some(line) => {
                    if let Some(item) = reading.sse.push_line(&line) {
                        break Some(item);
                    }
                    if reading.sse.buffered_len() > reading.limits.event {
                        return Err(too_large(name, BodyPart::Event, reading.limits.event).into());
                    }
                }
                None => break reading.sse.finish(),
            }
        };
        let Some(item) = item else {
            self.end_reading(host).await?;
            self.phase = Phase::Tail;
            return Ok(());
        };
        let data = match item {
            SseItem::Comment => {
                self.delta(ProviderDelta::new(ProviderDeltaKind::Progress));
                return Ok(());
            }
            SseItem::Data(data) => data,
        };
        if protocore::providers::text_tool_calls::py_strip(&data) == "[DONE]" {
            self.ended_cleanly = true;
            if let Some(reading) = self.reading.take() {
                reading
                    .finish_after_done(host, self.runtime.clone())
                    .await?;
            }
            self.phase = Phase::Tail;
            return Ok(());
        }
        let Some(Value::Object(chunk)) = json_loads(&data) else {
            if json_loads(&data).is_none() {
                tracing::debug!(target: LOGGER, "{name}: skipped an unreadable stream event");
            }
            return Ok(());
        };
        if let Some(error) = chunk.get("error").filter(|e| truthy(e))
            && !chunk.get("choices").is_some_and(truthy)
        {
            // An error after the 200: the status line said nothing, so the
            // chunk is the refusal.
            let wrapped = json_dumps(&json!({ "error": error }));
            return Err(inner
                .refused(
                    host,
                    &self.request,
                    &self.body,
                    stream_error_status(error),
                    &wrapped,
                    &Default::default(),
                )
                .await);
        }
        for delta in self.assembler.feed(&chunk) {
            self.delta(delta);
        }
        Ok(())
    }
}

/// What a `next` dropped before it ended leaves behind (a Rust caller that
/// gave up; a cancelled call of the host never drops, it unwinds): like a
/// generator that was thrown into, the stream is over, its response is closed
/// at once and its reservation, if still open, is released from a task.
struct Abandon<'a> {
    stream: &'a mut OpenAiStream,
    armed: bool,
}

impl Drop for Abandon<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.stream.phase = Phase::Done;
            self.stream.reading = None;
            self.stream.queue.clear();
            self.stream.release_from_task();
        }
    }
}

impl OpenAiStream {
    /// Release the open reservation from a task: for the paths that cannot
    /// await (a dropped future, a dropped stream). A callback of the host
    /// is made through the drive of the last call on the stream, detached.
    fn release_from_task(&mut self) {
        let reservation = self.reservation.take();
        if reservation.is_none() || self.inner.options.admission.is_none() {
            return;
        }
        let Some(handle) = self
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            tracing::error!(target: LOGGER, "{}: a stream was dropped outside its runtime; its reservation {:?} was not released", self.inner.endpoint.name, reservation);
            return;
        };
        let inner = Arc::clone(&self.inner);
        let ended = Arc::clone(&self.ended);
        let host = self.host.clone();
        handle.spawn(async move {
            let _ = inner
                .release_unsettled(&host, reservation.as_deref(), &ended)
                .await;
        });
    }
}

impl Drop for OpenAiStream {
    fn drop(&mut self) {
        // A stream dropped without `aclose`: the response goes with
        // `reading`; the reservation is released from a task.
        self.release_from_task();
    }
}

/// An `LlmError` as the exception a port raises: the class chain and message
/// of the reference's exception, the error itself (verdict included) as its
/// origin, for [`llm_error_of`].
pub fn llm_port_error(error: &LlmError) -> PortError {
    PortError::Exception(
        Raised::new(error.kind.class_chain(), error.message.clone())
            .with_origin(HostValue::new(error.clone())),
    )
}

/// The `LlmError` a native provider raised through a port.
pub fn llm_error_of(error: &PortError) -> Option<&LlmError> {
    error.raised().origin()?.downcast_ref::<LlmError>()
}

impl OpenAiStream {
    /// `await stream.__anext__()`: the next item, `None` at the end. For a
    /// caller that has no [`CallCx`]; the port's `next` is this. `host` is
    /// the task the call's callbacks run in.
    pub async fn next_item(&mut self, host: &Host) -> Result<Option<StreamItem>, PortError> {
        self.attend(host);
        let mut guard = Abandon {
            stream: self,
            armed: true,
        };
        let outcome = loop {
            if let Some(item) = guard.stream.queue.pop_front() {
                break Ok(Some(item));
            }
            if matches!(guard.stream.phase, Phase::Done) {
                break Ok(None);
            }
            if let Err(error) = guard.stream.step(host).await {
                break Err(guard.stream.fail(host, error).await);
            }
        };
        guard.armed = false;
        outcome
    }

    /// `await stream.aclose()`: close the response, release what was not
    /// settled; the stream yields nothing afterwards. What the release raises
    /// (a cancellation of the host) is returned.
    pub async fn close(&mut self, host: &Host) -> Result<(), PortError> {
        self.attend(host);
        self.phase = Phase::Done;
        self.queue.clear();
        let closed = self.end_reading(host).await;
        self.release(host).await?;
        closed
    }

    /// `await stream.aclose()` while the loop's own task closes it as a
    /// stream cut (`stream_cut_notice()` is the notice): the response is
    /// closed, a call the model had written to is settled
    /// ([`settle_cut`](Self::settle_cut)) and what is still not settled is
    /// released. The notice records what was settled.
    pub async fn close_cut(
        &mut self,
        host: &Host,
        notice: &mut StreamCutNotice,
    ) -> Result<(), PortError> {
        self.attend(host);
        let started = !matches!(self.phase, Phase::Fresh);
        self.phase = Phase::Done;
        self.queue.clear();
        let closed = self.end_reading(host).await;
        // `except GeneratorExit` of `_stream`: only a stream that had begun.
        let settled = if started {
            self.settle_cut(host, notice).await
        } else {
            Ok(())
        };
        // `_release_unsettled` is the `finally` of `stream_with_tools`: it runs
        // whatever the settlement raised, and the first error is the one told.
        let released = self.release(host).await;
        settled?;
        released?;
        closed
    }

    /// `_settle_cut`: account for a stream the loop cut once the model had
    /// written something.
    ///
    /// The usage the server already reported is observed and settled as it
    /// stands. A stream cut while the model was still writing has none, so it
    /// is settled with the adapter's estimate: the prompt as `estimate_spend`
    /// sizes it and the output written so far, observed and settled as
    /// `estimated` and incomplete. A stream cut before any output is left to
    /// the release: nothing is known about it. What was settled is recorded
    /// on `notice`, so the loop charges the run the same numbers. When the
    /// server sent no finish, the settlement carries the loop's
    /// (`notice.finish_reason`).
    async fn settle_cut(
        &mut self,
        host: &Host,
        notice: &mut StreamCutNotice,
    ) -> Result<(), PortError> {
        if self.ended.reported.load(Ordering::SeqCst) {
            return Ok(());
        }
        let raw = self.assembler.usage.clone().unwrap_or_default();
        let estimated = raw.is_empty();
        let normalized = if raw.is_empty() {
            let written = self.assembler.generated_text();
            if written.is_empty() {
                return Ok(());
            }
            let estimate = self
                .inner
                .estimate_spend(host, &self.request, &self.body, CallPurpose::Stream)
                .await?;
            let output_tokens = 1.max(self.inner.estimate(written));
            let mut usage = Map::new();
            for (key, value) in [
                ("input_tokens", estimate.prompt_tokens),
                ("output_tokens", output_tokens),
                ("cache_read_tokens", 0),
                ("cache_read_input_tokens", 0),
                ("cache_creation_input_tokens", 0),
                ("reasoning_tokens", 0),
                ("total_tokens", estimate.prompt_tokens + output_tokens),
            ] {
                usage.insert(key.into(), Value::from(value));
            }
            self.inner.priced(host, &self.request, usage).await?
        } else {
            let usage = normalize_usage(&raw)
                .map_err(|e| usage_out_of_range(&self.inner.endpoint.name, &e))
                .map_err(ProviderError::into_port)?;
            self.inner.priced(host, &self.request, usage).await?
        };
        self.ended.reported.store(true, Ordering::SeqCst);
        notice.usage = Some(normalized.clone());
        notice.estimated = estimated;
        let counted = Counted {
            raw: &raw,
            normalized: &normalized,
            estimated,
        };
        self.inner
            .observe_usage(
                host,
                &self.request,
                CallPurpose::Stream,
                counted,
                self.started,
            )
            .await?;
        let reservation = self.reservation.clone();
        self.inner
            .settle(
                host,
                reservation.as_deref(),
                &self.ended,
                counted,
                // When the server sent no finish, the settlement carries the
                // loop's.
                if self.assembler.finish_reason.is_some() {
                    None
                } else {
                    notice.finish_reason.as_deref()
                },
            )
            .await
    }
}

impl PortStream<StreamItem> for OpenAiStream {
    fn next<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, Option<StreamItem>> {
        host::run(Some(Arc::clone(cx.scope())), move |host| async move {
            self.next_item(&host).await
        })
    }

    fn aclose<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, ()> {
        host::run(Some(Arc::clone(cx.scope())), move |host| async move {
            self.close(&host).await
        })
    }

    fn aclose_cut<'a>(
        &'a mut self,
        cx: &CallCx,
        notice: &'a mut StreamCutNotice,
    ) -> PortFuture<'a, ()> {
        host::run(Some(Arc::clone(cx.scope())), move |host| async move {
            self.close_cut(&host, notice).await
        })
    }
}

impl LlmProvider for OpenAiCompatProvider {
    fn stream_with_tools<'a>(
        &'a self,
        _cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        // An async generator: calling it does nothing yet.
        let stream: ProviderStream = Box::new(OpenAiStream::new(Arc::clone(&self.inner), request));
        ready(Ok(stream))
    }

    fn complete_structured<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
        response_schema: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        host::run(Some(Arc::clone(cx.scope())), move |host| async move {
            self.complete_structured_in(&host, &request, &response_schema)
                .await
                .map_err(ProviderError::into_port)
        })
    }

    fn complete_text<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        host::run(Some(Arc::clone(cx.scope())), move |host| async move {
            self.complete_text_in(&host, &request)
                .await
                .map_err(ProviderError::into_port)
        })
    }

    /// The core's estimate; the loop re-anchors on the size the server
    /// reports.
    fn count_tokens(
        &self,
        _cx: &CallCx,
        text: &str,
        _model: Option<&str>,
    ) -> Result<i64, PortError> {
        Ok(self.count_text_tokens(text))
    }

    fn request_token_counter(&self) -> Option<&dyn RequestTokenCounter> {
        Some(self)
    }

    fn vision(&self) -> Option<&dyn protocore::ports::llm::VisionCapability> {
        Some(self)
    }
}

impl RequestTokenCounter for OpenAiCompatProvider {
    fn count_request_tokens<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, Option<i64>> {
        host::run(Some(Arc::clone(cx.scope())), move |host| async move {
            self.count_request_tokens_in(&host, &request)
                .await
                .map_err(ProviderError::into_port)
        })
    }
}

impl OpenAiCompatProvider {
    /// `vision_support`: what this endpoint does with images, read from its
    /// capabilities. An endpoint takes images only when its capabilities say
    /// so and an image loader was given.
    pub fn vision(&self) -> protocore::contracts::llm::VisionSupport {
        let caps = &self.inner.endpoint.capabilities;
        let Some(limits) = caps
            .images
            .as_ref()
            .filter(|_| self.inner.options.image_loader.is_some())
        else {
            return Default::default();
        };
        protocore::contracts::llm::VisionSupport {
            images: true,
            tool_result_images: true,
            native_tool_result_images: caps.tool_result_images,
            max_images: limits.max_images,
        }
    }
}

impl protocore::ports::llm::VisionCapability for OpenAiCompatProvider {
    fn vision_support(
        &self,
        _cx: &CallCx,
        _model: Option<&str>,
    ) -> Result<protocore::contracts::llm::VisionSupport, PortError> {
        Ok(self.vision())
    }
}

/// A `Raised` of the transport class chain, for the classification of host
/// exceptions the port layer hands back (`classify_transport_exception`).
pub fn classify_raised(raised: &Raised) -> Option<ProviderFailure> {
    classify_transport_exception(raised)
}
