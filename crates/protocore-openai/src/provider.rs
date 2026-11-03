// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/openai_compat/provider.py @ 5e0f073:
//! the reference provider for chat-completions servers, over `reqwest`.
//!
//! **No retries of its own** other than the first-byte resend, as in the
//! reference: the turn retries by the verdict a failure carries
//! (`ProviderFailure.retryable`, `retry_after_seconds`) under its
//! `LoopConstants`, so a retry here would double the attempts.
//!
//! **Cancellation** is dropping: a [`PortFuture`] made by
//! [`native`] is dropped when the turn cancels it, which drops the
//! `reqwest` request and with it the connection. The stream keeps its
//! response between `next` calls; [`PortStream::aclose`] and `Drop` close
//! it, and a reservation not settled is released from either.
//!
//! No lock is held in this module, and nothing here touches the host's
//! thread: the client lives on the runtime that polls the futures.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::future::BoxFuture;
use protocore::contracts::llm::{
    LLMObservabilityContext, LLMRequest, LLMResponse, LLMResponseUsage, LlmError, LlmErrorKind,
    ProviderDelta, ProviderDeltaKind, ProviderFailure, ProviderFailureReason as R,
    classify_transport_exception,
};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{ContentBlock, Message, MessageRole, StopReason, TextBlock};
use protocore::json_utils::{
    DumpOptions, PyStr, Value as PyValue, dumps, structured_json_candidates,
};
use protocore::ports::drive::{CallCx, PortStream};
use protocore::ports::llm::{LlmProvider, ProviderStream, RequestTokenCounter, StreamItem};
use protocore::ports::{HostValue, PortError, PortFuture, Raised, native};
use protocore::providers::spend::{
    ModelPricing, SpendEnd, SpendEstimate, SpendRefused, SpendSettlement, budget_error,
};
use protocore::runtime::token_counting::estimate_tokens;
use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};

use crate::failures::{classify_failure, error_for_response, read_error_body, stream_error_status};
use crate::http::{build_client, header_map, request_header_map, transport_error, with_headers};
use crate::spec::{EndpointSpec, SpecError};
use crate::stream::{
    AssemblerOptions, BodyLines, SseDecoder, SseItem, StreamAssembler, map_finish, normalize_usage,
};
use crate::tokenize::TokenizeCounter;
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
pub enum CallPurpose {
    Stream,
    Text,
    Structured,
}

impl CallPurpose {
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
#[derive(Clone, Debug)]
pub struct UsageObservation {
    pub endpoint: String,
    pub model: String,
    pub purpose: CallPurpose,
    pub raw: Map<String, Value>,
    pub normalized: Map<String, Value>,
    pub duration_seconds: f64,
    pub observability: Option<LLMObservabilityContext>,
}

/// `FailureObservation`: one refused request.
#[derive(Clone, Debug)]
pub struct FailureObservation {
    pub endpoint: String,
    pub model: String,
    pub status: i64,
    pub failure: Option<ProviderFailure>,
    pub error: LlmError,
    pub body: String,
    pub headers: std::collections::BTreeMap<String, String>,
    pub observability: Option<LLMObservabilityContext>,
}

/// `UsageObserver`. An error it returns is logged, never raised.
pub type UsageObserver =
    Arc<dyn Fn(UsageObservation) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
/// `FailureObserver`. An error it returns is logged, never raised.
pub type FailureObserver =
    Arc<dyn Fn(FailureObservation) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
/// `PricingLookup`: the price of a model, if one is known.
pub type PricingLookup = Arc<dyn Fn(&str) -> Option<ModelPricing> + Send + Sync>;

/// Why a spend admission did not reserve.
#[derive(Debug)]
pub enum ReserveError {
    /// `SpendRefused`: the budget says no.
    Refused(SpendRefused),
    /// Any other exception: it propagates as it is.
    Failed(PortError),
}

/// `ISpendAdmission`: asked before every call and told how it ended.
pub trait SpendAdmission: Send + Sync {
    fn reserve(
        &self,
        estimate: SpendEstimate,
    ) -> BoxFuture<'_, Result<Option<String>, ReserveError>>;
    fn settle<'a>(
        &'a self,
        reservation: &'a str,
        settlement: SpendSettlement,
    ) -> BoxFuture<'a, Result<(), String>>;
    fn release<'a>(
        &'a self,
        reservation: &'a str,
        outcome: SpendEnd,
        detail: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// What a provider is built with besides its endpoint.
#[derive(Clone, Default)]
pub struct ProviderOptions {
    pub image_loader: Option<ImageLoader>,
    pub on_usage: Option<UsageObserver>,
    pub on_failure: Option<FailureObserver>,
    pub admission: Option<Arc<dyn SpendAdmission>>,
    pub pricing: Option<PricingLookup>,
}

/// Why a provider could not be built.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error(transparent)]
    Spec(#[from] SpecError),
    #[error(transparent)]
    Client(#[from] crate::http::ClientError),
    #[error("{0}")]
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
    /// The stream of `request`, without the port's witness.
    pub fn stream(&self, request: LLMRequest) -> OpenAiStream {
        OpenAiStream::new(Arc::clone(&self.inner), request)
    }

    pub fn new(endpoint: EndpointSpec, options: ProviderOptions) -> Result<Self, BuildError> {
        endpoint.validate()?;
        let client = build_client(&endpoint)?;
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
                Some(TokenizeCounter::new(
                    client.clone(),
                    &endpoint.counting_root(),
                    dialect,
                    headers,
                    &endpoint.name,
                ))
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

    pub fn endpoint(&self) -> &EndpointSpec {
        &self.inner.endpoint
    }

    /// `build_body`: the JSON body for `request`.
    pub async fn build_body(&self, request: &LLMRequest, stream: bool) -> Map<String, Value> {
        self.inner.build_body(request, stream).await
    }

    /// `request_headers`: the headers for `request` (`None` for a call
    /// outside one).
    pub fn request_headers(&self, request: Option<&LLMRequest>) -> Vec<(String, String)> {
        request_headers(&self.inner.endpoint, request)
    }

    /// `complete_text`.
    pub async fn complete_text_async(&self, request: &LLMRequest) -> Result<LLMResponse, LlmError> {
        let body = self.inner.build_body(request, false).await;
        self.inner.complete(request, body, CallPurpose::Text).await
    }

    /// `complete_structured`: a JSON completion; the object is validated here
    /// and returned as its JSON text.
    pub async fn complete_structured_async(
        &self,
        request: &LLMRequest,
        response_schema: &Map<String, Value>,
    ) -> Result<LLMResponse, LlmError> {
        let inner = &self.inner;
        let mut body = inner.build_body(request, false).await;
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
            .complete(request, body, CallPurpose::Structured)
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
            ));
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
    ) -> Result<Option<i64>, LlmError> {
        let Some(counter) = self.inner.counter.as_ref().filter(|c| c.available()) else {
            return Ok(None);
        };
        let body = self.inner.build_body(request, false).await;
        counter.count(&body).await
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

    async fn build_body(&self, request: &LLMRequest, stream: bool) -> Map<String, Value> {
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
            self.options.image_loader.as_ref(),
        )
        .await;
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
        body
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
    fn estimate_spend(
        &self,
        request: &LLMRequest,
        body: &Map<String, Value>,
        purpose: CallPurpose,
    ) -> SpendEstimate {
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
        let pricing = self
            .options
            .pricing
            .as_ref()
            .and_then(|lookup| lookup(&request.model));
        SpendEstimate {
            endpoint: self.endpoint.name.clone(),
            model: request.model.clone(),
            purpose: purpose.as_str().to_owned(),
            prompt_tokens,
            max_output_tokens: request.max_tokens,
            cost_usd: pricing.map(|p| p.estimate(prompt_tokens as f64, request.max_tokens as f64)),
            observability: request.observability.clone(),
        }
    }

    /// `_reserve`.
    async fn reserve(
        &self,
        request: &LLMRequest,
        body: &Map<String, Value>,
        purpose: CallPurpose,
    ) -> Result<Option<String>, LlmError> {
        let Some(admission) = &self.options.admission else {
            return Ok(None);
        };
        let estimate = self.estimate_spend(request, body, purpose);
        match admission.reserve(estimate).await {
            Ok(reservation) => Ok(reservation),
            Err(ReserveError::Refused(refused)) => {
                let (message, failure) = budget_error(&self.endpoint.name, &refused);
                Err(LlmError::new(
                    LlmErrorKind::Provider,
                    message,
                    None,
                    Some(failure),
                ))
            }
            Err(ReserveError::Failed(error)) => Err(LlmError::new(
                LlmErrorKind::Provider,
                error.to_string(),
                None,
                None,
            )),
        }
    }

    /// `_priced`: the usage with `cost_usd` from the price table, when the
    /// server reported none.
    fn priced(
        &self,
        request: &LLMRequest,
        mut normalized: Map<String, Value>,
    ) -> Map<String, Value> {
        if normalized.contains_key("cost_usd") || !reported_counts(&normalized) {
            return normalized;
        }
        if let Some(pricing) = self
            .options
            .pricing
            .as_ref()
            .and_then(|lookup| lookup(&request.model))
            && let Some(cost) = serde_json::Number::from_f64(pricing.cost_of(&normalized))
        {
            normalized.insert("cost_usd".into(), Value::Number(cost));
        }
        normalized
    }

    /// `_settle`.
    async fn settle(
        &self,
        reservation: Option<&str>,
        ended: &SpendState,
        raw: &Map<String, Value>,
        normalized: &Map<String, Value>,
    ) {
        let (Some(reservation), Some(admission)) = (reservation, &self.options.admission) else {
            return;
        };
        ended.settled.store(true, Ordering::SeqCst);
        let settlement = SpendSettlement {
            usage: normalized.clone(),
            raw: raw.clone(),
            cost_usd: normalized.get("cost_usd").and_then(Value::as_f64),
            complete: reported_counts(normalized),
        };
        if let Err(error) = admission.settle(reservation, settlement).await {
            // The answer arrived and was paid for; a ledger that failed to
            // book it must not take the answer away from the run.
            tracing::error!(target: LOGGER, exc = %error, "{}: the spend admission failed to settle {reservation}", self.endpoint.name);
        }
    }

    /// `_release_unsettled`.
    async fn release_unsettled(&self, reservation: Option<&str>, ended: &SpendState) {
        let (Some(reservation), Some(admission)) = (reservation, &self.options.admission) else {
            return;
        };
        if ended.settled.load(Ordering::SeqCst) {
            return;
        }
        let outcome = ended.outcome();
        let detail = if outcome == SpendEnd::Refused {
            "the server refused the request"
        } else {
            "the request ended without a usage report"
        };
        if let Err(error) = admission.release(reservation, outcome, detail).await {
            // Runs while the call's own error or cancellation is in flight;
            // raising here would replace it.
            tracing::error!(target: LOGGER, exc = %error, "{}: the spend admission failed to release {reservation}", self.endpoint.name);
        }
    }

    /// `_observe_usage`.
    async fn observe_usage(
        &self,
        request: &LLMRequest,
        purpose: CallPurpose,
        raw: &Map<String, Value>,
        normalized: &Map<String, Value>,
        started: Instant,
    ) {
        let Some(observer) = &self.options.on_usage else {
            return;
        };
        let observation = UsageObservation {
            endpoint: self.endpoint.name.clone(),
            model: request.model.clone(),
            purpose,
            raw: raw.clone(),
            normalized: normalized.clone(),
            duration_seconds: started.elapsed().as_secs_f64(),
            observability: request.observability.clone(),
        };
        if let Err(error) = observer(observation).await {
            // A ledger that failed to record must not fail the answer it recorded.
            tracing::error!(target: LOGGER, exc = %error, "{}: the usage observer raised", self.endpoint.name);
        }
    }

    /// `_refused`: the error for a refusal, after the failure observer has
    /// heard it.
    async fn refused(
        &self,
        request: &LLMRequest,
        body: &Map<String, Value>,
        status: i64,
        text: &str,
        headers: &std::collections::BTreeMap<String, String>,
    ) -> LlmError {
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
            if let Err(error) = observer(observation).await {
                // Observing is a side effect; the refusal stays the caller's error.
                tracing::error!(target: LOGGER, exc = %error, "{}: the failure observer raised", self.endpoint.name);
            }
        }
        error
    }

    /// `_complete`.
    async fn complete(
        self: &Arc<Self>,
        request: &LLMRequest,
        body: Map<String, Value>,
        purpose: CallPurpose,
    ) -> Result<LLMResponse, LlmError> {
        let reservation = self.reserve(request, &body, purpose).await?;
        let ended = Arc::new(SpendState::default());
        // The release must run on every way out, a dropped future included:
        // the guard releases from a task when this future is dropped.
        let mut guard = ReleaseGuard::new(self, reservation.clone(), &ended);
        let result = self
            .complete_admitted(request, &body, purpose, &ended, reservation.as_deref())
            .await;
        guard.disarm();
        self.release_unsettled(reservation.as_deref(), &ended).await;
        result
    }

    async fn complete_admitted(
        &self,
        request: &LLMRequest,
        body: &Map<String, Value>,
        purpose: CallPurpose,
        ended: &SpendState,
        reservation: Option<&str>,
    ) -> Result<LLMResponse, LlmError> {
        let started = Instant::now();
        let payload = Bytes::from(serde_json::to_vec(body).unwrap_or_default());
        let response = with_headers(
            self.client.post(self.endpoint.url("/chat/completions")),
            &self.headers_for(request)?,
        )
        .body(payload)
        .send()
        .await
        .map_err(|error| transport_error(&self.endpoint.name, &error))?;
        let status = i64::from(response.status().as_u16());
        let headers = header_map(response.headers());
        let bytes = response
            .bytes()
            .await
            .map_err(|error| transport_error(&self.endpoint.name, &error))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if status >= 400 {
            ended.refused.store(true, Ordering::SeqCst);
            return Err(self.refused(request, body, status, &text, &headers).await);
        }
        let Some(data) = json_loads(&text) else {
            return Err(LlmError::new(
                LlmErrorKind::Provider,
                format!("{}: the reply is not JSON", self.endpoint.name),
                None,
                Some(ProviderFailure::new(R::ServerError, true, head(&text, 300))),
            ));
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
        let normalized = self.priced(request, normalize_usage(&raw_usage));
        self.observe_usage(request, purpose, &raw_usage, &normalized, started)
            .await;
        self.settle(reservation, ended, &raw_usage, &normalized)
            .await;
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

/// How one admitted call is ending: settled, or which way it failed. Shared
/// with the guard that releases from a task when a call is dropped.
#[derive(Debug, Default)]
struct SpendState {
    settled: AtomicBool,
    refused: AtomicBool,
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
}

impl ReleaseGuard {
    fn new(inner: &Arc<Inner>, reservation: Option<String>, ended: &Arc<SpendState>) -> Self {
        Self {
            inner: Arc::clone(inner),
            reservation,
            ended: Arc::clone(ended),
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
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let inner = Arc::clone(&self.inner);
        let ended = Arc::clone(&self.ended);
        handle.spawn(async move {
            inner.release_unsettled(Some(&reservation), &ended).await;
        });
    }
}

/// `_reported_counts`: whether the server reported any token count.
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

struct Reading {
    response: reqwest::Response,
    lines: BodyLines,
    pending: VecDeque<String>,
    sse: SseDecoder,
    eof: bool,
}

impl Reading {
    /// The next line of the body; `None` when it is over.
    async fn next_line(&mut self) -> Result<Option<String>, reqwest::Error> {
        loop {
            if let Some(line) = self.pending.pop_front() {
                return Ok(Some(line));
            }
            if self.eof {
                return Ok(None);
            }
            match self.response.chunk().await? {
                Some(chunk) => self.pending.extend(self.lines.push(&chunk)),
                None => {
                    self.eof = true;
                    self.pending.extend(self.lines.finish());
                }
            }
        }
    }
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
}

impl OpenAiStream {
    fn new(inner: Arc<Inner>, request: LLMRequest) -> Self {
        let caps = &inner.endpoint.capabilities;
        let assembler = StreamAssembler::new(AssemblerOptions {
            repair_partial_arguments: caps.repair_partial_arguments,
            keep_reasoning_details: caps.replay_reasoning_details,
            text_tool_calls: caps.text_tool_calls.clone(),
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
        }
    }

    fn delta(&mut self, delta: ProviderDelta) {
        self.queue.push_back(StreamItem::Delta(delta));
    }

    /// The generator ended with an exception: the `finally` of
    /// `stream_with_tools` releases what was not settled.
    async fn fail(&mut self, error: LlmError) -> PortError {
        self.phase = Phase::Done;
        self.reading = None;
        self.release().await;
        llm_port_error(&error)
    }

    async fn release(&mut self) {
        let reservation = self.reservation.take();
        self.inner
            .release_unsettled(reservation.as_deref(), &self.ended)
            .await;
    }

    async fn step(&mut self) -> Result<(), LlmError> {
        match self.phase {
            Phase::Fresh => {
                self.started = Instant::now();
                self.body = self.inner.build_body(&self.request, true).await;
                self.payload = Bytes::from(serde_json::to_vec(&self.body).unwrap_or_default());
                self.reservation = self
                    .inner
                    .reserve(&self.request, &self.body, CallPurpose::Stream)
                    .await?;
                self.phase = Phase::Opening { silent: 0 };
            }
            Phase::Opening { silent } => self.open(silent).await?,
            Phase::Reading => self.read_event().await?,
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
                    ));
                }
                for delta in self.assembler.close() {
                    self.delta(delta);
                }
                self.phase = Phase::Settling;
            }
            Phase::Settling => {
                let raw = self.assembler.usage.clone().unwrap_or_default();
                let normalized = self.inner.priced(&self.request, normalize_usage(&raw));
                self.inner
                    .observe_usage(
                        &self.request,
                        CallPurpose::Stream,
                        &raw,
                        &normalized,
                        self.started,
                    )
                    .await;
                // Settled before the usage is yielded: the loop may stop
                // reading at `finish`, and a settlement placed after the last
                // yield would then never run.
                let reservation = self.reservation.clone();
                self.inner
                    .settle(reservation.as_deref(), &self.ended, &raw, &normalized)
                    .await;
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
                self.release().await;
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
    async fn open(&mut self, silent: i64) -> Result<(), LlmError> {
        let inner = Arc::clone(&self.inner);
        let name = &inner.endpoint.name;
        let timeout = inner.endpoint.first_byte_timeout_seconds;
        let headers = inner.headers_for(&self.request)?;
        let began = Instant::now();
        let mut answered_at: Option<Instant> = None;
        let attempt = async {
            let response = with_headers(
                inner.client.post(inner.endpoint.url("/chat/completions")),
                &headers,
            )
            .body(self.payload.clone())
            .send()
            .await?;
            answered_at = Some(Instant::now());
            let mut reading = Reading {
                response,
                lines: BodyLines::default(),
                pending: VecDeque::new(),
                sse: SseDecoder::default(),
                eof: false,
            };
            if reading.response.status().as_u16() >= 400 {
                return Ok::<_, reqwest::Error>(reading);
            }
            // The first line, whatever it is; a body that ended empty is read
            // as such later.
            if reading.pending.is_empty() && !reading.eof {
                loop {
                    match reading.response.chunk().await? {
                        Some(chunk) => reading.pending.extend(reading.lines.push(&chunk)),
                        None => {
                            reading.eof = true;
                            reading.pending.extend(reading.lines.finish());
                        }
                    }
                    if !reading.pending.is_empty() || reading.eof {
                        break;
                    }
                }
            }
            Ok(reading)
        };
        let outcome = if timeout > 0.0 {
            tokio::time::timeout(
                Duration::try_from_secs_f64(timeout).unwrap_or(Duration::MAX),
                attempt,
            )
            .await
            .ok()
        } else {
            Some(attempt.await)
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
                ));
            }
            // Said before the next attempt waits its own window: the core's
            // idle watchdog counts from the last delta.
            self.delta(ProviderDelta::new(ProviderDeltaKind::Progress));
            self.phase = Phase::Opening { silent };
            return Ok(());
        };
        let reading = outcome.map_err(|error| transport_error(name, &error))?;
        if silent > 0 {
            tracing::warn!(
                target: LOGGER,
                "{name}: the resent {} request answered after {:.1}s",
                self.request.model,
                began.elapsed().as_secs_f64()
            );
        }
        let status = i64::from(reading.response.status().as_u16());
        if status >= 400 {
            let headers = header_map(reading.response.headers());
            let bytes = reading
                .response
                .bytes()
                .await
                .map_err(|error| transport_error(name, &error))?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            self.ended.refused.store(true, Ordering::SeqCst);
            return Err(inner
                .refused(&self.request, &self.body, status, &text, &headers)
                .await);
        }
        self.reading = Some(reading);
        self.phase = Phase::Reading;
        Ok(())
    }

    /// One event of the body: `sse_events` and the `async for data` of
    /// `_stream`.
    async fn read_event(&mut self) -> Result<(), LlmError> {
        let inner = Arc::clone(&self.inner);
        let name = &inner.endpoint.name;
        let Some(reading) = self.reading.as_mut() else {
            self.phase = Phase::Tail;
            return Ok(());
        };
        let item = loop {
            match reading.next_line().await {
                Err(error) => return Err(transport_error(name, &error)),
                Ok(Some(line)) => {
                    if let Some(item) = reading.sse.push_line(&line) {
                        break Some(item);
                    }
                }
                Ok(None) => break reading.sse.finish(),
            }
        };
        let Some(item) = item else {
            self.reading = None;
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
            self.reading = None;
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

/// What a cancelled `next` leaves behind: like a generator that took a
/// `CancelledError`, the stream is over; its response is closed at once and
/// its reservation, if still open, is released from a task.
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
    /// await (a dropped future, a dropped stream).
    fn release_from_task(&mut self) {
        let reservation = self.reservation.take();
        if reservation.is_none() || self.inner.options.admission.is_none() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let inner = Arc::clone(&self.inner);
        let ended = Arc::clone(&self.ended);
        handle.spawn(async move {
            inner
                .release_unsettled(reservation.as_deref(), &ended)
                .await;
        });
    }
}

impl Drop for OpenAiStream {
    fn drop(&mut self) {
        // A stream dropped without `aclose` (a cancelled drive): the response
        // goes with `reading`; the reservation is released from a task.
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
    /// Rust host that has no [`CallCx`]; the port's `next` is this.
    pub async fn next_item(&mut self) -> Result<Option<StreamItem>, PortError> {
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
            if let Err(error) = guard.stream.step().await {
                break Err(guard.stream.fail(error).await);
            }
        };
        guard.armed = false;
        outcome
    }

    /// `await stream.aclose()`: close the response, release what was not
    /// settled; the stream yields nothing afterwards.
    pub async fn close(&mut self) {
        self.phase = Phase::Done;
        self.reading = None;
        self.queue.clear();
        self.release().await;
    }
}

impl PortStream<StreamItem> for OpenAiStream {
    fn next<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, Option<StreamItem>> {
        native(self.next_item())
    }

    fn aclose<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, ()> {
        native(async move {
            self.close().await;
            Ok(())
        })
    }
}

impl LlmProvider for OpenAiCompatProvider {
    fn stream_with_tools<'a>(
        &'a self,
        _cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        let inner = Arc::clone(&self.inner);
        native(async move {
            let stream: ProviderStream = Box::new(OpenAiStream::new(inner, request));
            Ok(stream)
        })
    }

    fn complete_structured<'a>(
        &'a self,
        _cx: &CallCx,
        request: LLMRequest,
        response_schema: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        native(async move {
            self.complete_structured_async(&request, &response_schema)
                .await
                .map_err(|error| llm_port_error(&error))
        })
    }

    fn complete_text<'a>(
        &'a self,
        _cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        native(async move {
            self.complete_text_async(&request)
                .await
                .map_err(|error| llm_port_error(&error))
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
        if text.is_empty() {
            return Ok(0);
        }
        Ok(self.inner.estimate(text).max(1))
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
        _cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, Option<i64>> {
        native(async move {
            self.count_request_tokens_async(&request)
                .await
                .map_err(|error| llm_port_error(&error))
        })
    }
}

impl protocore::ports::llm::VisionCapability for OpenAiCompatProvider {
    /// What this endpoint does with images, read from its capabilities. An
    /// endpoint takes images only when its capabilities say so and an image
    /// loader was given.
    fn vision_support(
        &self,
        _cx: &CallCx,
        _model: Option<&str>,
    ) -> Result<protocore::contracts::llm::VisionSupport, PortError> {
        let caps = &self.inner.endpoint.capabilities;
        let Some(limits) = caps
            .images
            .as_ref()
            .filter(|_| self.inner.options.image_loader.is_some())
        else {
            return Ok(Default::default());
        };
        Ok(protocore::contracts::llm::VisionSupport {
            images: true,
            tool_result_images: true,
            native_tool_result_images: caps.tool_result_images,
            max_images: limits.max_images,
        })
    }
}

/// A `Raised` of the transport class chain, for the classification of host
/// exceptions the port layer hands back (`classify_transport_exception`).
pub fn classify_raised(raised: &Raised) -> Option<ProviderFailure> {
    classify_transport_exception(raised)
}
