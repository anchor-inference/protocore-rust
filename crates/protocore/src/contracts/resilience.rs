// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/resilience.py @ 5e0f073: the
//! backend-agnostic failure taxonomy, the decision a policy makes about a
//! failure, the retry-budget bucket and the description of one transport
//! call. `IResilienceClassifier` and `IToolTransport` are port traits.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::types::{ContractModel, lax, str_enum};

/// The default message of a transport error.
pub const TOOL_TRANSPORT_ERROR_MESSAGE: &str = "tool transport error";
/// The default message of an exhausted retry budget.
pub const RETRY_BUDGET_EXHAUSTED_MESSAGE: &str = "transport retry budget exhausted";
/// `TransportCallSpec.method_class` when none is named.
pub const DEFAULT_METHOD_CLASS: &str = "essential_read";

/// An error of the universal resilience layer.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum ResilienceError {
    /// `ResilienceError` itself.
    #[error("{0}")]
    Other(String),
    /// `ToolTransportError`: a tool or VM transport call failed.
    #[error("{message}")]
    Transport {
        /// The error text.
        message: String,
        /// The seconds the transport asked to wait before a retry, when it said.
        retry_after_seconds: Option<f64>,
    },
    /// `ToolTransportTimeout`: the call exceeded its deadline.
    #[error("{message}")]
    Timeout {
        /// The error text.
        message: String,
        /// The seconds the transport asked to wait before a retry, when it said.
        retry_after_seconds: Option<f64>,
    },
    /// `ToolTransportRetryBudgetExhausted`: the host's failure-rate budget
    /// suppressed a retry; finalizing is recommended.
    #[error("{message}")]
    RetryBudgetExhausted {
        /// The error text.
        message: String,
        /// The host whose budget suppressed the retry.
        host_key: String,
        /// The class of the method that was not retried.
        method_class: String,
    },
}

impl ResilienceError {
    /// Whether the error recommends finalizing the run now (a class attribute
    /// of the budget-exhausted error).
    pub fn finalization_recommended(&self) -> bool {
        matches!(self, Self::RetryBudgetExhausted { .. })
    }

    /// Whether the error is a `ToolTransportError` (or a subclass).
    pub fn is_transport(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

str_enum!(
    /// What kind of failure, independent of the backend.
    ResilienceErrorClass {
        /// Transient/flaky failure that may clear on its own — network blip, 5xx, single-VM hiccup,
        /// transport read-timeout. Retryable subject to the budget + deadline reserve + idempotency
        /// stance.
        TransientRetryable = "transient_retryable",
        /// Provider/host signalled a rate limit (429 / quota / pushback). Retryable, and the
        /// backoff HONOURS a server-stated reset when one is known: a backend attaches the reset
        /// window as `ToolTransportError.retry_after_seconds` (or on the classified verdict), and
        /// the policy prefers `max(server_reset, jittered_backoff)` with the server reset taken
        /// verbatim. Sleeping a generic short backoff while the host's window is still closed only
        /// re-issues into the same limit, so the server reset is authoritative when present and the
        /// deadline-reserve gate (not the generic backoff cap) decides whether a large reset still
        /// leaves room to retry.
        RateLimited = "rate_limited",
        /// A failure where the right move is to REBUILD the client/connection before retrying, not
        /// re-issue on the same (likely dead) socket. Covers a timeout that warrants a fresh client
        /// AND a reset/broken-pipe class (`ECONNRESET` / `EPIPE` — a stale keep-alive socket).
        /// Retryable; the action is `ResilienceAction.rebuild_and_retry`, and the universal wrapper
        /// invokes the transport's optional `rebuild()` hook before the retry.
        TimeoutRebuild = "timeout_rebuild",
        /// The request exceeded the model/context window — COMPRESS, do not failover
        /// (`context_overflow -> COMPRESS`). Not a transport retry; handled by the loop's
        /// compaction path.
        ContextOverflow = "context_overflow",
        /// The request/argument body itself is too large — SHRINK it (drop blocks / chunk the tool
        /// call) then retry (`payload_too_large -> shrink+retry`).
        PayloadTooLarge = "payload_too_large",
        /// A deterministic NO — auth/billing/policy-blocked/model-not-found / a malformed
        /// deterministic 4xx. Retrying unchanged hits the same wall; abort (or hand to a fallback
        /// model where one is configured).
        DeterministicAbort = "deterministic_abort",
        /// Unclassifiable. Default-safe: retry once with backoff under the budget, then abort (the
        /// conservative `unknown -> retry with backoff` strategy plus the `classify-don't-retry`
        /// bias toward giving up on a failing host).
        Unknown = "unknown",
    }
);

/// Classes worth a retry.
pub const RETRYABLE_ERROR_CLASSES: &[ResilienceErrorClass] = &[
    ResilienceErrorClass::TransientRetryable,
    ResilienceErrorClass::RateLimited,
    ResilienceErrorClass::TimeoutRebuild,
    ResilienceErrorClass::Unknown,
];

/// Classes that say the transport is down.
pub const TRANSPORT_DOWN_ERROR_CLASSES: &[ResilienceErrorClass] = &[
    ResilienceErrorClass::TransientRetryable,
    ResilienceErrorClass::RateLimited,
    ResilienceErrorClass::TimeoutRebuild,
];

str_enum!(
    /// The neutral recovery strategy chosen for a classified failure.
    ResilienceAction {
        /// Re-attempt the same request immediately (transient, first retries).
        Retry = "retry",
        /// Wait a (jittered, decorrelated) backoff, then retry. Used for rate-limit /
        /// repeated-transient / unknown.
        BackoffAndRetry = "backoff_and_retry",
        /// Rebuild the client/connection, then retry (timeout_rebuild).
        RebuildAndRetry = "rebuild_and_retry",
        /// Compress/compact the request (context_overflow) then retry.
        CompressAndRetry = "compress_and_retry",
        /// Shrink the request/argument body (payload_too_large) then retry.
        ShrinkAndRetry = "shrink_and_retry",
        /// Stop retrying and finalise on best evidence — the structured give-up emitted on
        /// retry-budget exhaustion / deadline-reserve pressure (`finalization_recommended`).
        FinalizeNow = "finalize_now",
        /// No recovery available — surface the failure as terminal.
        Abort = "abort",
    }
);

/// One classify-then-act verdict.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResilienceDecision {
    /// What kind of failure it was.
    pub error_class: ResilienceErrorClass,
    /// What to do about it.
    pub action: ResilienceAction,
    /// Whether a retry is permitted AFTER honouring budget + deadline + idempotency. `False` for
    /// `abort` / `finalize_now` / a non-idempotent transient.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub retryable: bool,
    /// Advisory backoff before the retry. `0.0` for immediate-retry / non-retry actions.
    #[serde(default, deserialize_with = "lax::float")]
    pub backoff_seconds: f64,
    /// When `True` the caller should finalise on best evidence rather than retry (budget exhaustion
    /// / deadline pressure).
    #[serde(default, deserialize_with = "lax::boolean")]
    pub finalization_recommended: bool,
    /// Short telemetry string — the underlying wire reason when known (mirrors the host classifier
    /// `reason` for audit).
    #[serde(default)]
    pub reason_detail: String,
}

impl ContractModel for ResilienceDecision {
    fn validate(&self) -> Result<(), String> {
        if self.backoff_seconds.is_nan() || self.backoff_seconds < 0.0 {
            return Err("backoff_seconds: Input should be greater than or equal to 0".into());
        }
        Ok(())
    }
}

/// A token bucket for the failure-rate retry budget (mutable).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RetryBudgetState {
    /// The tokens in the bucket now.
    #[serde(deserialize_with = "lax::float")]
    pub tokens: f64,
    /// The bucket's capacity.
    #[serde(deserialize_with = "lax::float")]
    pub max_tokens: f64,
    /// The tokens a success puts back.
    #[serde(deserialize_with = "lax::float")]
    pub token_ratio: f64,
    /// Below this share of the capacity a retry is suppressed.
    #[serde(deserialize_with = "lax::float")]
    pub suppress_below_ratio: f64,
}

impl RetryBudgetState {
    /// A fresh, full bucket.
    pub fn full(max_tokens: f64, token_ratio: f64, suppress_below_ratio: f64) -> Self {
        Self {
            tokens: max_tokens,
            max_tokens,
            token_ratio,
            suppress_below_ratio,
        }
    }

    /// The token level at or below which a retry is suppressed.
    pub fn suppress_threshold(&self) -> f64 {
        self.max_tokens * self.suppress_below_ratio
    }

    /// Whether the next retry must be suppressed (bucket too low).
    pub fn should_suppress_retry(&self) -> bool {
        self.tokens <= self.suppress_threshold()
    }

    /// Spend one token on an issued retry (floored at 0).
    pub fn consume_retry(&mut self) {
        self.tokens = (self.tokens - 1.0).max(0.0);
    }

    /// Deposit `token_ratio` tokens on a success (capped).
    pub fn deposit_success(&mut self) {
        self.tokens = self.max_tokens.min(self.tokens + self.token_ratio);
    }
}

impl ContractModel for RetryBudgetState {
    fn validate(&self) -> Result<(), String> {
        if self.max_tokens.is_nan() || self.max_tokens <= 0.0 {
            return Err("max_tokens: Input should be greater than 0".into());
        }
        if self.token_ratio.is_nan() || self.token_ratio < 0.0 {
            return Err("token_ratio: Input should be greater than or equal to 0".into());
        }
        if self.suppress_below_ratio.is_nan() || !(0.0..=1.0).contains(&self.suppress_below_ratio) {
            return Err("suppress_below_ratio: Input should be between 0 and 1".into());
        }
        Ok(())
    }
}

fn default_method_class() -> String {
    DEFAULT_METHOD_CLASS.to_owned()
}

fn default_true() -> bool {
    true
}

/// A neutral description of one tool or VM transport call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TransportCallSpec {
    /// Stable per-host identifier (hashed URL) for budget bucketing. Empty when budgeting is off.
    #[serde(default)]
    pub host_key: String,
    /// Agent-facing tool/verb name (telemetry only).
    #[serde(default)]
    pub tool: String,
    /// Backend method name (telemetry only).
    #[serde(default)]
    pub method: String,
    /// Coarse value class — `optional_discovery` | `essential_read` | `mutation` | `terminal`.
    /// Drains cheap discovery first; protects the rest (budget method-keying).
    #[serde(default = "default_method_class")]
    pub method_class: String,
    /// Whether re-issuing the SAME request is safe. `False` for mutations — the universal layer
    /// then classifies-but-does-not-retry (read-back is the caller's job).
    #[serde(default = "default_true", deserialize_with = "lax::boolean")]
    pub idempotent: bool,
    /// Per-call deadline hint (0 = backend default). The universal layer only ever SHRINKS this to
    /// fit a finalization reserve — never widens it (never-raise-the-deadline).
    #[serde(default, deserialize_with = "lax::int")]
    pub timeout_ms: i64,
    /// Backend-specific passthrough (request payload handle, etc.).
    #[serde(default)]
    pub extra: Map<String, Value>,
}

impl Default for TransportCallSpec {
    fn default() -> Self {
        Self {
            host_key: String::new(),
            tool: String::new(),
            method: String::new(),
            method_class: default_method_class(),
            idempotent: true,
            timeout_ms: 0,
            extra: Map::new(),
        }
    }
}

impl ContractModel for TransportCallSpec {
    fn validate(&self) -> Result<(), String> {
        if self.timeout_ms < 0 {
            return Err("timeout_ms: Input should be greater than or equal to 0".into());
        }
        Ok(())
    }
}
