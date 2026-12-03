// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/llm.py @ 5e0f073: the data of LLM
//! access - requests, stream deltas, responses, the provider-failure verdict
//! and the error family a provider raises.
//!
//! The provider Protocols (`ILLMProvider.stream_with_tools`,
//! `IRequestTokenCounter`, `IVisionCapability`, `IProviderChain`) are port
//! traits (`crate::ports::llm`), which also carry the reference's reading of
//! a stream: the first item decides whether it is a stream of
//! [`ProviderDelta`] or of [`LLMStreamEvent`], and items of the other kind are
//! dropped ([`crate::ports::llm::StreamItem`]).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::types::{ContractModel, Message, StopReason, ToolDefinition, lax, str_enum};
use crate::ports::Raised;

str_enum!(
    /// What kind of failure a provider reported, as far as the loop acts on it.
    ProviderFailureReason {
        /// The credentials were refused; another key or vendor may accept.
        Auth = "auth",
        /// The credentials are revoked or invalid for good.
        AuthPermanent = "auth_permanent",
        /// The account is out of balance at this vendor.
        Billing = "billing",
        /// A spend cap the HOST enforces refused the call before or instead of the vendor. Every
        /// rung of the chain and every narrowed request meets the same cap, so nothing in the loop
        /// retries or moves past it.
        Budget = "budget",
        /// The endpoint could not be reached: refused, reset, unreachable, a name that does not
        /// resolve. Says nothing about the request, so a sibling provider gets the next try.
        Connection = "connection",
        /// The prompt does not fit the model's window; fixed by compaction.
        ContextOverflow = "context_overflow",
        /// The structured-output form of the request was rejected.
        FormatError = "format_error",
        /// An attached image is over the endpoint's limit.
        ImageTooLarge = "image_too_large",
        /// A grammar the endpoint compiles from the tool schemas was refused.
        LlamaCppGrammarPattern = "llama_cpp_grammar_pattern",
        /// The request needs a long-context tier this account does not have.
        LongContextTier = "long_context_tier",
        /// The endpoint does not serve the model name.
        ModelNotFound = "model_not_found",
        /// A long-context beta refused for the account's credential type.
        OauthLongContextBetaForbidden = "oauth_long_context_beta_forbidden",
        /// The endpoint is over capacity right now.
        Overloaded = "overloaded",
        /// The request body is over the endpoint's size limit.
        PayloadTooLarge = "payload_too_large",
        /// The vendor refused the content on policy grounds.
        ProviderPolicyBlocked = "provider_policy_blocked",
        /// A quota or rate window is closed.
        RateLimit = "rate_limit",
        /// A 5xx, or a reply the endpoint could not finish.
        ServerError = "server_error",
        /// A reasoning payload replayed from another model was refused.
        ThinkingSignature = "thinking_signature",
        /// The request or the stream ran out of time.
        Timeout = "timeout",
        /// The adapter could not place the failure.
        Unknown = "unknown",
    }
);

use ProviderFailureReason as R;

/// Reasons a sibling provider is worth a try for.
pub const PROVIDER_ADVANCE_REASONS: &[ProviderFailureReason] = &[
    R::Auth,
    R::AuthPermanent,
    R::Billing,
    R::Connection,
    R::ModelNotFound,
    R::Overloaded,
    R::RateLimit,
    R::ServerError,
    R::Timeout,
];

/// Reasons the same request is not worth another attempt for.
pub const PERMANENT_FAILURE_REASONS: &[ProviderFailureReason] = &[
    R::Auth,
    R::AuthPermanent,
    R::Billing,
    R::Budget,
    R::ContextOverflow,
    R::FormatError,
    R::ImageTooLarge,
    R::LlamaCppGrammarPattern,
    R::LongContextTier,
    R::ModelNotFound,
    R::OauthLongContextBetaForbidden,
    R::PayloadTooLarge,
    R::ProviderPolicyBlocked,
    R::ThinkingSignature,
];

/// Reasons narrowing the tool surface could not get past.
pub const SURFACE_INDEPENDENT_FAILURE_REASONS: &[ProviderFailureReason] = &[
    R::Auth,
    R::AuthPermanent,
    R::Billing,
    R::Budget,
    R::ImageTooLarge,
    R::ModelNotFound,
    R::OauthLongContextBetaForbidden,
    R::ProviderPolicyBlocked,
    R::ThinkingSignature,
];

impl ProviderFailureReason {
    /// Whether the failure moves a provider chain on to its next rung.
    pub fn advances_provider(self) -> bool {
        PROVIDER_ADVANCE_REASONS.contains(&self)
    }

    /// Whether retrying the same request cannot succeed.
    pub fn is_permanent(self) -> bool {
        PERMANENT_FAILURE_REASONS.contains(&self)
    }

    /// Whether the failure holds for any request, whatever tools or messages it carries.
    pub fn is_surface_independent(self) -> bool {
        SURFACE_INDEPENDENT_FAILURE_REASONS.contains(&self)
    }
}

/// An adapter's verdict on one provider failure, attached to the raised error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderFailure {
    /// Why the provider failed.
    pub reason: ProviderFailureReason,
    /// Whether sending the SAME request to the same endpoint again could work. Outranks the reason
    /// when the two disagree: the adapter set both from one response, and the flag is its answer to
    /// exactly this question.
    #[serde(deserialize_with = "lax::boolean")]
    pub retryable: bool,
    /// The request's structured-output form (a forced tool, a JSON schema) was refused, and the
    /// same question asked as prompted JSON may be answered. Read only by the strategies that have
    /// such a fallback.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub should_fallback: bool,
    /// A server-stated wait (`Retry-After`, a rate-limit reset header), in seconds from now.
    /// Lengthens the backoff before a retry on the same endpoint, never past the configured
    /// ceiling.
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub retry_after_seconds: Option<f64>,
    /// The provider's own words, for a person reading why the run ended.
    #[serde(default)]
    pub provider_message: String,
}

impl ProviderFailure {
    /// A verdict of `reason` with the retry, compress and fallback flags it implies.
    pub fn new(
        reason: ProviderFailureReason,
        retryable: bool,
        provider_message: impl Into<String>,
    ) -> Self {
        Self {
            reason,
            retryable,
            should_fallback: false,
            retry_after_seconds: None,
            provider_message: provider_message.into(),
        }
    }
}

impl ContractModel for ProviderFailure {
    fn validate(&self) -> Result<(), String> {
        if self
            .retry_after_seconds
            .is_some_and(|seconds| seconds.is_nan() || seconds < 0.0)
        {
            return Err("retry_after_seconds: Input should be greater than or equal to 0".into());
        }
        Ok(())
    }
}

/// The classes of the reference's provider-error family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LlmErrorKind {
    /// `LLMError`, the base.
    Base,
    /// `LLMRateLimitError`: a 429 or rate-limit signal.
    RateLimit,
    /// `LLMTimeoutError`: the request timed out or the stream stalled.
    Timeout,
    /// `LLMContextWindowExceeded`: the request exceeded the context window.
    ContextWindowExceeded,
    /// `LLMProviderError`: a 5xx, a transient 4xx, the network.
    Provider,
    /// `LLMStreamIdleError`: no delta within the idle window.
    StreamIdle,
    /// `MaxOutputTokensExhausted`: the max-output recovery rounds ran out.
    MaxOutputTokensExhausted,
}

const LLM_MODULE: &str = "protocore.contracts.llm";

impl LlmErrorKind {
    /// The class name in the reference.
    pub const fn class_name(self) -> &'static str {
        match self {
            Self::Base => "LLMError",
            Self::RateLimit => "LLMRateLimitError",
            Self::Timeout => "LLMTimeoutError",
            Self::ContextWindowExceeded => "LLMContextWindowExceeded",
            Self::Provider => "LLMProviderError",
            Self::StreamIdle => "LLMStreamIdleError",
            Self::MaxOutputTokensExhausted => "MaxOutputTokensExhausted",
        }
    }

    /// The class attribute `retryable` of the class.
    pub const fn retryable_by_default(self) -> bool {
        matches!(
            self,
            Self::RateLimit | Self::Timeout | Self::Provider | Self::StreamIdle
        )
    }

    /// The qualified class chain, most derived first, as a [`Raised`] states it.
    pub fn class_chain(self) -> Vec<String> {
        let mut chain = vec![format!("{LLM_MODULE}.{}", self.class_name())];
        if self != Self::Base {
            chain.push(format!("{LLM_MODULE}.LLMError"));
        }
        chain.push("builtins.Exception".into());
        chain.push("builtins.BaseException".into());
        chain
    }

    /// The kind a raised exception is, by its class chain.
    pub fn of_raised(raised: &Raised) -> Option<Self> {
        [
            Self::RateLimit,
            Self::Timeout,
            Self::ContextWindowExceeded,
            Self::Provider,
            Self::StreamIdle,
            Self::MaxOutputTokensExhausted,
            Self::Base,
        ]
        .into_iter()
        .find(|kind| raised.is_instance(&format!("{LLM_MODULE}.{}", kind.class_name())))
    }
}

/// The fields of the verdict object a raised error carried, as the
/// terminal's `error` event reads them one by one (`query.py:6396-6411`):
/// the reason as `getattr(reason, "value", reason)` gives it, whatever its
/// taxonomy and type (an HTTP status stays a number), and each flag as
/// `bool(...)` when the object has it. Set by a host whose verdict is not a
/// [`ProviderFailure`] of this crate; `None` reads the fields off
/// [`LlmError::classified`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassifiedFields {
    /// The verdict's `reason`, as the error carried it.
    pub reason: Option<serde_json::Value>,
    /// Its `retryable` flag.
    pub retryable: Option<bool>,
    /// Its `should_compress` flag.
    pub should_compress: Option<bool>,
    /// Its `should_fallback` flag.
    pub should_fallback: Option<bool>,
}

/// An error of the provider-error family.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct LlmError {
    /// Which error of the family it is.
    pub kind: LlmErrorKind,
    /// The error text.
    pub message: String,
    /// Whether retrying the request may succeed.
    pub retryable: bool,
    /// The adapter's verdict, when the adapter classified the failure.
    pub classified: Option<ProviderFailure>,
    /// The verdict object's own fields, when it was not a [`ProviderFailure`].
    pub classified_fields: Option<Box<ClassifiedFields>>,
    /// The sizes a rejection reported; `LLMContextWindowExceeded` only.
    /// Boxed, with the verdict's fields, so the error stays small enough to
    /// be returned by value on every fallible path of a provider.
    pub window: Option<Box<WindowSizes>>,
}

/// The sizes of a context-window rejection (`LLMContextWindowExceeded`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowSizes {
    /// The model's context window, when the provider said.
    pub context_window: Option<i64>,
    /// The input tokens of the request, when the provider said.
    pub input_tokens: Option<i64>,
    /// The output tokens the request asked for, when the provider said.
    pub requested_output_tokens: Option<i64>,
}

impl LlmError {
    /// `Kind(message, retryable=..., classified=...)`: a verdict sets
    /// `retryable` from itself, an explicit flag wins over both.
    pub fn new(
        kind: LlmErrorKind,
        message: impl Into<String>,
        retryable: Option<bool>,
        classified: Option<ProviderFailure>,
    ) -> Self {
        let mut flag = kind.retryable_by_default();
        if let Some(verdict) = &classified {
            flag = verdict.retryable;
        }
        if let Some(explicit) = retryable {
            flag = explicit;
        }
        Self {
            kind,
            message: message.into(),
            retryable: flag,
            classified,
            classified_fields: None,
            window: None,
        }
    }

    /// `LLMContextWindowExceeded(message, context_window=..., ...)`.
    pub fn context_window_exceeded(
        message: impl Into<String>,
        context_window: Option<i64>,
        input_tokens: Option<i64>,
        requested_output_tokens: Option<i64>,
    ) -> Self {
        Self {
            window: Some(Box::new(WindowSizes {
                context_window,
                input_tokens,
                requested_output_tokens,
            })),
            ..Self::new(LlmErrorKind::ContextWindowExceeded, message, None, None)
        }
    }

    /// `exc.context_window`.
    pub fn context_window(&self) -> Option<i64> {
        self.window.as_ref().and_then(|w| w.context_window)
    }

    /// `exc.input_tokens`.
    pub fn input_tokens(&self) -> Option<i64> {
        self.window.as_ref().and_then(|w| w.input_tokens)
    }

    /// `exc.requested_output_tokens`.
    pub fn requested_output_tokens(&self) -> Option<i64> {
        self.window.as_ref().and_then(|w| w.requested_output_tokens)
    }
}

impl LlmError {
    /// The verdict's fields as the terminal's `error` event carries them.
    pub fn classified_fields(&self) -> Option<ClassifiedFields> {
        if let Some(fields) = &self.classified_fields {
            return Some((**fields).clone());
        }
        self.classified.as_ref().map(|verdict| ClassifiedFields {
            reason: Some(serde_json::Value::from(verdict.reason.as_str())),
            retryable: Some(verdict.retryable),
            // `ProviderFailure` has no `should_compress`.
            should_compress: None,
            should_fallback: Some(verdict.should_fallback),
        })
    }
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LlmError {}

/// The typed verdict an error carries (`provider_failure_of`): its own, else
/// the one its class implies (rate limit, timeout, idle stream, context
/// overflow), else none.
pub fn provider_failure_of(error: &LlmError) -> Option<ProviderFailure> {
    if let Some(verdict) = &error.classified {
        return Some(verdict.clone());
    }
    let reason = match error.kind {
        LlmErrorKind::RateLimit => R::RateLimit,
        LlmErrorKind::Timeout | LlmErrorKind::StreamIdle => R::Timeout,
        LlmErrorKind::ContextWindowExceeded => R::ContextOverflow,
        _ => return None,
    };
    Some(ProviderFailure::new(
        reason,
        error.retryable,
        error.message.clone(),
    ))
}

/// A usable wait in seconds from a foreign verdict, or `None`.
fn positive_seconds(value: Option<&Value>) -> Option<f64> {
    let seconds = match value? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => crate::contracts::types::lax::python_float(text)?,
        _ => return None,
    };
    (seconds > 0.0).then_some(seconds)
}

/// A verdict of a foreign shape (an object with `reason`, `retryable`, ...)
/// read as a [`ProviderFailure`] (`_lift_verdict`); `error_retryable` is the
/// raised error's own flag.
pub fn lift_verdict(
    error_retryable: bool,
    verdict: &Map<String, Value>,
) -> Option<ProviderFailure> {
    let raw = verdict.get("reason").filter(|value| !value.is_null())?;
    let value = match raw {
        Value::String(text) => text.clone(),
        other => crate::json_utils::marker::text(other),
    };
    let reason = value.parse::<ProviderFailureReason>().unwrap_or(R::Unknown);
    let retryable = match verdict.get("retryable") {
        Some(Value::Bool(flag)) => *flag,
        _ => {
            error_retryable
                && !value
                    .parse::<ProviderFailureReason>()
                    .is_ok_and(R::is_permanent)
        }
    };
    Some(ProviderFailure {
        reason,
        retryable,
        should_fallback: verdict
            .get("should_fallback")
            .is_some_and(crate::contracts::types::is_truthy),
        retry_after_seconds: positive_seconds(verdict.get("retry_after_seconds")),
        provider_message: verdict
            .get("provider_message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

/// The verdict for a failure to reach the endpoint at all
/// (`classify_transport_exception`) for one raised exception: a
/// `TimeoutError` is `timeout`, a `ConnectionError` or `socket.gaierror`
/// is `connection`. The reference also walks `__cause__`/`__context__` and
/// reads `OSError.errno`; a [`Raised`] carries neither, so the host side
/// that has the exception object answers those.
pub fn classify_transport_exception(raised: &Raised) -> Option<ProviderFailure> {
    let message = if raised.message().is_empty() {
        raised.class().rsplit('.').next().unwrap_or("").to_owned()
    } else {
        raised.message().to_owned()
    };
    if raised.is_instance("builtins.TimeoutError") {
        return Some(ProviderFailure::new(R::Timeout, true, message));
    }
    if raised.is_instance("builtins.ConnectionError") || raised.is_instance("socket.gaierror") {
        return Some(ProviderFailure::new(R::Connection, true, message));
    }
    None
}

/// Non-secret provider-call correlation metadata.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LLMObservabilityContext {
    /// The tenant of the run.
    #[serde(default)]
    pub tenant_id: Option<String>,
    /// The run that made the call.
    #[serde(default)]
    pub run_id: Option<String>,
    /// The run that started it, for a child run.
    #[serde(default)]
    pub parent_run_id: Option<String>,
    /// The session of the run.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Who the run acts for.
    #[serde(default)]
    pub principal_id: Option<String>,
    /// The agent the run belongs to.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// What the call is for (the turn, a summary, a judge, ...).
    #[serde(default)]
    pub call_purpose: Option<String>,
    /// The category the purpose falls under, for cost accounting.
    #[serde(default)]
    pub call_category: Option<String>,
    /// The key a provider routes this conversation's prompt cache by, when it is not the session's
    /// own. Providers that keep a prompt cache per machine route by a key the client names (a body
    /// field such as `prompt_cache_key`, or a header), and a request that reaches another machine
    /// pays for its whole prefix again. A fork that starts with its source's history is cached with
    /// the source only when it is routed by the source's key, so the run states it here (from
    /// :attr:`~protocore.runtime.query_engine.QueryEngineConfig.cache_key`) rather than the adapter
    /// learning it through a side channel. `None` means "route by the session"; read it through
    /// :meth:`routing_key`.
    #[serde(default)]
    pub cache_key: Option<String>,
}

impl LLMObservabilityContext {
    /// The key to route this request's prompt cache by: the first non-empty
    /// of `cache_key`, `session_id`, `run_id`.
    pub fn routing_key(&self) -> Option<&str> {
        [&self.cache_key, &self.session_id, &self.run_id]
            .into_iter()
            .filter_map(Option::as_deref)
            .find(|key| !key.is_empty())
    }
}

impl ContractModel for LLMObservabilityContext {}

/// `LLMRequest.max_tokens` when none is given.
pub const DEFAULT_MAX_TOKENS: i64 = 4096;

fn default_max_tokens() -> i64 {
    DEFAULT_MAX_TOKENS
}

/// A single inference request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LLMRequest {
    /// The model to call.
    pub model: String,
    /// The conversation sent, in order.
    pub messages: Vec<std::sync::Arc<Message>>,
    /// The tools the model may call.
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,
    /// The most output tokens the model may produce.
    #[serde(default = "default_max_tokens", deserialize_with = "lax::int")]
    pub max_tokens: i64,
    /// `None` means the caller has no opinion: an adapter omits the field and the host (a
    /// per-model setting, or the server's own generation config) decides. A number is the caller's
    /// explicit choice and wins over both.
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub temperature: Option<f64>,
    /// Provider-neutral control keys; an adapter reads the ones it knows and never sends them to
    /// the wire verbatim. Two of them constrain the tool choice, and a request carries at most one:
    ///
    /// * `forced_tool_choice`: a tool NAME the reply must call; render it as the provider's
    ///   native single-tool choice (OpenAI-compatible:
    ///   `{"type": "function", "function": {"name": ...}}`);
    /// * `tool_choice_required`: `True` when the reply must call SOME advertised tool and may
    ///   not answer in prose; render it as the native "any tool" choice (OpenAI-compatible:
    ///   `tool_choice="required"`).
    ///
    /// An adapter without support for either ignores it: the runtime drops what a constrained
    /// turn returns beyond what it admits, so the request is merely less efficient. A provider
    /// that rejects the constraint outright should surface that as a non-retryable error, not a
    /// transient one. `enable_thinking` travels with `reasoning_effort`; an explicit `False`
    /// must reach the wire as thinking off, not as "provider default".
    #[serde(default)]
    pub extra: Map<String, Value>,
    /// Correlation metadata for the provider's logs.
    #[serde(default)]
    pub observability: Option<LLMObservabilityContext>,
    /// How the loop will read the stream, not what is asked: set when it will stop reading the
    /// message once it has seen more whole tool calls than this. Once the message has begun more
    /// calls than that, an adapter that assembles calls from a stream may send a call's
    /// `tool_use_stop` as soon as the next call begins, instead of with the finish, when that call
    /// and every call before it are whole; the stops still leave in the order the calls began.
    /// `None`, or fewer calls than that, changes nothing: the message streams exactly as it would
    /// without it. Like `observability` it is not part of the request's content, so no digest or
    /// manifest of the request reads it, and an adapter without the behaviour ignores it.
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub close_finished_tool_calls_after: Option<i64>,
}

impl LLMRequest {
    /// A request of `messages` to `model` with every other field at its default.
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> Self {
        Self::from_shared(
            model,
            messages.into_iter().map(std::sync::Arc::new).collect(),
        )
    }

    /// Build a request over messages the caller already shares, without copying them.
    pub fn from_shared(model: impl Into<String>, messages: Vec<std::sync::Arc<Message>>) -> Self {
        Self {
            model: model.into(),
            messages,
            tools: Vec::new(),
            max_tokens: DEFAULT_MAX_TOKENS,
            temperature: None,
            extra: Map::new(),
            observability: None,
            close_finished_tool_calls_after: None,
        }
    }
}

impl ContractModel for LLMRequest {
    fn validate(&self) -> Result<(), String> {
        if self
            .close_finished_tool_calls_after
            .is_some_and(|count| count < 0)
        {
            return Err(
                "close_finished_tool_calls_after: Input should be greater than or equal to 0"
                    .into(),
            );
        }
        self.messages
            .iter()
            .try_for_each(|message| message.validate())?;
        self.tools.iter().try_for_each(ContractModel::validate)
    }
}

/// Token usage summary.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LLMResponseUsage {
    /// Input tokens billed.
    #[serde(default, deserialize_with = "lax::int")]
    pub input_tokens: i64,
    /// Output tokens billed.
    #[serde(default, deserialize_with = "lax::int")]
    pub output_tokens: i64,
    /// Input tokens read from the provider's prompt cache.
    #[serde(default, deserialize_with = "lax::int")]
    pub cache_read_tokens: i64,
    /// Anthropic-shape — tokens served from cache this turn.
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub cache_read_input_tokens: Option<i64>,
    /// Anthropic-shape — tokens written to cache this turn.
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub cache_creation_input_tokens: Option<i64>,
    /// OpenAI / vLLM shape — cached prompt tokens (mirrors `prompt_tokens_details.cached_tokens`).
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub cached_tokens: Option<i64>,
    /// Best-effort response cost in USD when the adapter can source it from provider metadata or
    /// configured local-model pricing.
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub response_cost_usd: Option<f64>,
}

impl ContractModel for LLMResponseUsage {}

/// An Anthropic-aligned streaming event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LLMStreamEvent {
    /// The event's name (`message_start`, `content_block_delta`, ...).
    pub name: String,
    /// The event's payload.
    #[serde(default)]
    pub payload: Map<String, Value>,
}

impl ContractModel for LLMStreamEvent {}

str_enum!(
    /// Normalised provider-stream delta kinds.
    ProviderDeltaKind {
        /// Visible text.
        Text = "text",
        /// Reasoning text.
        Thinking = "thinking",
        /// A sign of life of a provider that is still working, without content.
        Progress = "progress",
        /// A tool call opens.
        ToolUseStart = "tool_use_start",
        /// More of a tool call's arguments.
        ToolUseInput = "tool_use_input",
        /// A tool call closes.
        ToolUseStop = "tool_use_stop",
        /// The model stopped; the delta carries why.
        Finish = "finish",
        /// Token usage.
        Usage = "usage",
    }
);

str_enum!(
    /// Why the provider ended the stream (`ProviderDelta.finish_reason`).
    FinishReason {
        /// The model finished on its own.
        Stop = "stop",
        /// The model stopped to call tools.
        ToolUse = "tool_use",
        /// The output limit cut the model off.
        Length = "length",
        /// The provider's content filter stopped the model.
        ContentFilter = "content_filter",
    }
);

/// A normalised provider streaming envelope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProviderDelta {
    /// Which kind of delta it is.
    pub kind: ProviderDeltaKind,
    /// Text the delta carries.
    #[serde(default)]
    pub content: Option<String>,
    /// The tool call the delta belongs to.
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// The tool's name, on the delta that opens a call.
    #[serde(default)]
    pub tool_name: Option<String>,
    /// A fragment of the call's JSON arguments.
    #[serde(default)]
    pub tool_input_delta: Option<String>,
    /// The call's arguments, once complete.
    #[serde(default)]
    pub tool_input_final: Option<Map<String, Value>>,
    /// Why the provider stopped, on the last delta.
    #[serde(default)]
    pub finish_reason: Option<FinishReason>,
    /// Token usage, when the provider reports it.
    #[serde(default)]
    pub usage: Option<Map<String, Value>>,
    /// Whether the delta closes the current block.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub is_block_end: bool,
    /// The open call was cut by the output-token cap (`finish_reason="length"`).
    #[serde(default, deserialize_with = "lax::boolean")]
    pub truncated_by_output_cap: bool,
    /// The arguments stream was incomplete, whatever closed it.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub args_partial_truncated: bool,
    /// Opaque reasoning records for the assistant message this stream builds.
    #[serde(default)]
    pub reasoning_items: Option<Vec<Map<String, Value>>>,
    /// Set on a `thinking` delta whose provider chunk also carries answer text or a tool-call
    /// fragment, which the adapter yields right after it, or the server's finish reason, which ends
    /// the message there. Some servers end the reasoning and begin the answer in one chunk (a
    /// reasoning parser under speculative decoding, a gateway that flushes on a timer); an adapter
    /// that splits such a chunk into deltas marks its thinking half. The loop reads the message as
    /// no longer reasoning alone from this delta on, so `reasoning_only_stream_cut_ratio` never
    /// stops the stream between the two halves, nor on a chunk that ends it. Default `false`: a
    /// chunk that carries only reasoning.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub answer_follows: bool,
}

impl ProviderDelta {
    /// A delta of `kind` with every other field at its default.
    pub fn new(kind: ProviderDeltaKind) -> Self {
        Self {
            kind,
            content: None,
            tool_call_id: None,
            tool_name: None,
            tool_input_delta: None,
            tool_input_final: None,
            finish_reason: None,
            usage: None,
            is_block_end: false,
            truncated_by_output_cap: false,
            args_partial_truncated: false,
            reasoning_items: None,
            answer_follows: false,
        }
    }

    /// A text delta.
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: Some(content.into()),
            ..Self::new(ProviderDeltaKind::Text)
        }
    }
}

impl ContractModel for ProviderDelta {}

/// The final response after stream completion.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LLMResponse {
    /// The assistant message the stream produced.
    pub message: Message,
    /// Why the model stopped.
    pub stop_reason: StopReason,
    /// The tokens the request used.
    #[serde(default)]
    pub usage: LLMResponseUsage,
}

impl ContractModel for LLMResponse {
    fn validate(&self) -> Result<(), String> {
        self.message.validate()
    }
}

str_enum!(
    /// The lifetime a cache breakpoint asks for.
    CacheControlType {
        /// The provider's default cache lifetime.
        Ephemeral = "ephemeral",
        /// A five-minute cache lifetime.
        FiveMinutes = "5m",
        /// A one-hour cache lifetime.
        OneHour = "1h",
    }
);

/// A single cache-control placement hint for prompt caching (a dataclass).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CacheBreakpoint {
    /// The message the breakpoint goes on, by index.
    pub message_index: i64,
    /// The cache-control type to set.
    pub cache_control_type: CacheControlType,
    /// Why the breakpoint is there, for logs.
    pub rationale: String,
}

/// What a provider's model can do with images.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VisionSupport {
    /// The model reads images at all.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub images: bool,
    /// Images a tool returns reach the model, wherever the adapter places them.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub tool_result_images: bool,
    /// They are placed inside the tool result itself, as Anthropic's `tool_result` content takes
    /// them, rather than in a turn that follows it.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub native_tool_result_images: bool,
    /// How many images one request may carry, when a limit is known.
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub max_images: Option<i64>,
}

impl ContractModel for VisionSupport {
    fn validate(&self) -> Result<(), String> {
        if self.max_images.is_some_and(|count| count < 0) {
            return Err("max_images: Input should be greater than or equal to 0".into());
        }
        Ok(())
    }
}

impl StreamCutNotice {
    /// A notice that says the loop finishes the message it cut as `finish_reason`.
    pub fn new(finish_reason: Option<String>) -> Self {
        Self {
            usage: None,
            estimated: false,
            finish_reason,
        }
    }
}

/// What a provider is told when the loop closes its stream as a stream cut
/// (`StreamCutNotice`).
///
/// The loop stops reading a message once its tool calls are past what the
/// admission runs, and closes the stream while the model may still be
/// writing. A provider that accounts for the cut call on that close records
/// here the usage it accounted for: `usage` holds the normalised token counts
/// (`input_tokens`, `output_tokens`, `cache_read_tokens`,
/// `cache_creation_input_tokens`), and `estimated` is `true` when the server
/// had not reported them and they are the provider's estimate.
///
/// The loop adopts usage the server reported, so the run and the provider's
/// ledger hold the same numbers. An estimate it does not adopt: the loop
/// charges the run its own estimate of the cut message, and the provider's
/// ledger keeps the provider's, which may differ. A provider that records
/// nothing leaves the loop to its own estimate.
///
/// The loop stops reading a message either once its tool calls are past what
/// the admission runs, or once it has only reasoned up to
/// `reasoning_only_stream_cut_ratio` of its output cap. `finish_reason` is
/// how the loop finishes the message it cut, for a provider that records a
/// finish for the call when the server sent none: `tool_use` when the
/// message's tool calls were past what the admission runs, `length` when it
/// had only reasoned up to its limit.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct StreamCutNotice {
    /// The usage the provider accounted for, when it did.
    pub usage: Option<Map<String, Value>>,
    /// Whether `usage` is the provider's estimate.
    pub estimated: bool,
    /// How the loop finishes the message it cut.
    pub finish_reason: Option<String>,
}
