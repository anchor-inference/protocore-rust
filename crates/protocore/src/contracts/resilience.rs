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
        message: String,
        retry_after_seconds: Option<f64>,
    },
    /// `ToolTransportTimeout`: the call exceeded its deadline.
    #[error("{message}")]
    Timeout {
        message: String,
        retry_after_seconds: Option<f64>,
    },
    /// `ToolTransportRetryBudgetExhausted`: the host's failure-rate budget
    /// suppressed a retry; finalizing is recommended.
    #[error("{message}")]
    RetryBudgetExhausted {
        message: String,
        host_key: String,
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
        TransientRetryable = "transient_retryable",
        RateLimited = "rate_limited",
        TimeoutRebuild = "timeout_rebuild",
        ContextOverflow = "context_overflow",
        PayloadTooLarge = "payload_too_large",
        DeterministicAbort = "deterministic_abort",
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
        Retry = "retry",
        BackoffAndRetry = "backoff_and_retry",
        RebuildAndRetry = "rebuild_and_retry",
        CompressAndRetry = "compress_and_retry",
        ShrinkAndRetry = "shrink_and_retry",
        FinalizeNow = "finalize_now",
        Abort = "abort",
    }
);

/// One classify-then-act verdict.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResilienceDecision {
    pub error_class: ResilienceErrorClass,
    pub action: ResilienceAction,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub retryable: bool,
    #[serde(default, deserialize_with = "lax::float")]
    pub backoff_seconds: f64,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub finalization_recommended: bool,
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
    #[serde(deserialize_with = "lax::float")]
    pub tokens: f64,
    #[serde(deserialize_with = "lax::float")]
    pub max_tokens: f64,
    #[serde(deserialize_with = "lax::float")]
    pub token_ratio: f64,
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
    #[serde(default)]
    pub host_key: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub method: String,
    #[serde(default = "default_method_class")]
    pub method_class: String,
    #[serde(default = "default_true", deserialize_with = "lax::boolean")]
    pub idempotent: bool,
    #[serde(default, deserialize_with = "lax::int")]
    pub timeout_ms: i64,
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
