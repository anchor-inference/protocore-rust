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
        Auth = "auth",
        AuthPermanent = "auth_permanent",
        Billing = "billing",
        Budget = "budget",
        Connection = "connection",
        ContextOverflow = "context_overflow",
        FormatError = "format_error",
        ImageTooLarge = "image_too_large",
        LlamaCppGrammarPattern = "llama_cpp_grammar_pattern",
        LongContextTier = "long_context_tier",
        ModelNotFound = "model_not_found",
        OauthLongContextBetaForbidden = "oauth_long_context_beta_forbidden",
        Overloaded = "overloaded",
        PayloadTooLarge = "payload_too_large",
        ProviderPolicyBlocked = "provider_policy_blocked",
        RateLimit = "rate_limit",
        ServerError = "server_error",
        ThinkingSignature = "thinking_signature",
        Timeout = "timeout",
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
    pub fn advances_provider(self) -> bool {
        PROVIDER_ADVANCE_REASONS.contains(&self)
    }

    pub fn is_permanent(self) -> bool {
        PERMANENT_FAILURE_REASONS.contains(&self)
    }

    pub fn is_surface_independent(self) -> bool {
        SURFACE_INDEPENDENT_FAILURE_REASONS.contains(&self)
    }
}

/// An adapter's verdict on one provider failure, attached to the raised error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderFailure {
    pub reason: ProviderFailureReason,
    #[serde(deserialize_with = "lax::boolean")]
    pub retryable: bool,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub should_fallback: bool,
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub retry_after_seconds: Option<f64>,
    #[serde(default)]
    pub provider_message: String,
}

impl ProviderFailure {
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
    pub reason: Option<serde_json::Value>,
    pub retryable: Option<bool>,
    pub should_compress: Option<bool>,
    pub should_fallback: Option<bool>,
}

/// An error of the provider-error family.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct LlmError {
    pub kind: LlmErrorKind,
    pub message: String,
    pub retryable: bool,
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
    pub context_window: Option<i64>,
    pub input_tokens: Option<i64>,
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
        other => other.to_string(),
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
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub parent_run_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub principal_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub call_purpose: Option<String>,
    #[serde(default)]
    pub call_category: Option<String>,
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
    pub model: String,
    pub messages: Vec<std::sync::Arc<Message>>,
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,
    #[serde(default = "default_max_tokens", deserialize_with = "lax::int")]
    pub max_tokens: i64,
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub extra: Map<String, Value>,
    #[serde(default)]
    pub observability: Option<LLMObservabilityContext>,
}

impl LLMRequest {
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
        }
    }
}

impl ContractModel for LLMRequest {
    fn validate(&self) -> Result<(), String> {
        self.messages
            .iter()
            .try_for_each(|message| message.validate())?;
        self.tools.iter().try_for_each(ContractModel::validate)
    }
}

/// Token usage summary.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LLMResponseUsage {
    #[serde(default, deserialize_with = "lax::int")]
    pub input_tokens: i64,
    #[serde(default, deserialize_with = "lax::int")]
    pub output_tokens: i64,
    #[serde(default, deserialize_with = "lax::int")]
    pub cache_read_tokens: i64,
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub cache_read_input_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub cache_creation_input_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub cached_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub response_cost_usd: Option<f64>,
}

impl ContractModel for LLMResponseUsage {}

/// An Anthropic-aligned streaming event.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LLMStreamEvent {
    pub name: String,
    #[serde(default)]
    pub payload: Map<String, Value>,
}

impl ContractModel for LLMStreamEvent {}

str_enum!(
    /// Normalised provider-stream delta kinds.
    ProviderDeltaKind {
        Text = "text",
        Thinking = "thinking",
        Progress = "progress",
        ToolUseStart = "tool_use_start",
        ToolUseInput = "tool_use_input",
        ToolUseStop = "tool_use_stop",
        Finish = "finish",
        Usage = "usage",
    }
);

str_enum!(
    /// Why the provider ended the stream (`ProviderDelta.finish_reason`).
    FinishReason { Stop = "stop", ToolUse = "tool_use", Length = "length", ContentFilter = "content_filter" }
);

/// A normalised provider streaming envelope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProviderDelta {
    pub kind: ProviderDeltaKind,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_input_delta: Option<String>,
    #[serde(default)]
    pub tool_input_final: Option<Map<String, Value>>,
    #[serde(default)]
    pub finish_reason: Option<FinishReason>,
    #[serde(default)]
    pub usage: Option<Map<String, Value>>,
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
    pub message: Message,
    pub stop_reason: StopReason,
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
    CacheControlType { Ephemeral = "ephemeral", FiveMinutes = "5m", OneHour = "1h" }
);

/// A single cache-control placement hint for prompt caching (a dataclass).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CacheBreakpoint {
    pub message_index: i64,
    pub cache_control_type: CacheControlType,
    pub rationale: String,
}

/// What a provider's model can do with images.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VisionSupport {
    #[serde(default, deserialize_with = "lax::boolean")]
    pub images: bool,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub tool_result_images: bool,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub native_tool_result_images: bool,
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
