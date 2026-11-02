// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Universal resilience contracts (pure core, backend-agnostic).

use indexmap::IndexMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResilienceErrorClass {
    TransientRetryable,
    RateLimited,
    TimeoutRebuild,
    ContextOverflow,
    PayloadTooLarge,
    DeterministicAbort,
    Unknown,
}

impl ResilienceErrorClass {
    pub const ALL: [Self; 7] = [
        Self::TransientRetryable,
        Self::RateLimited,
        Self::TimeoutRebuild,
        Self::ContextOverflow,
        Self::PayloadTooLarge,
        Self::DeterministicAbort,
        Self::Unknown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TransientRetryable => "transient_retryable",
            Self::RateLimited => "rate_limited",
            Self::TimeoutRebuild => "timeout_rebuild",
            Self::ContextOverflow => "context_overflow",
            Self::PayloadTooLarge => "payload_too_large",
            Self::DeterministicAbort => "deterministic_abort",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "transient_retryable" => Ok(Self::TransientRetryable),
            "rate_limited" => Ok(Self::RateLimited),
            "timeout_rebuild" => Ok(Self::TimeoutRebuild),
            "context_overflow" => Ok(Self::ContextOverflow),
            "payload_too_large" => Ok(Self::PayloadTooLarge),
            "deterministic_abort" => Ok(Self::DeterministicAbort),
            "unknown" => Ok(Self::Unknown),
            other => Err(format!("invalid ResilienceErrorClass: {other}")),
        }
    }

    pub fn is_retryable(self) -> bool {
        RETRYABLE_ERROR_CLASSES.contains(&self)
    }
}

impl fmt::Display for ResilienceErrorClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub const RETRYABLE_ERROR_CLASSES: [ResilienceErrorClass; 4] = [
    ResilienceErrorClass::TransientRetryable,
    ResilienceErrorClass::RateLimited,
    ResilienceErrorClass::TimeoutRebuild,
    ResilienceErrorClass::Unknown,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResilienceAction {
    Retry,
    BackoffAndRetry,
    RebuildAndRetry,
    CompressAndRetry,
    ShrinkAndRetry,
    FinalizeNow,
    Abort,
}

impl ResilienceAction {
    pub const ALL: [Self; 7] = [
        Self::Retry,
        Self::BackoffAndRetry,
        Self::RebuildAndRetry,
        Self::CompressAndRetry,
        Self::ShrinkAndRetry,
        Self::FinalizeNow,
        Self::Abort,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::BackoffAndRetry => "backoff_and_retry",
            Self::RebuildAndRetry => "rebuild_and_retry",
            Self::CompressAndRetry => "compress_and_retry",
            Self::ShrinkAndRetry => "shrink_and_retry",
            Self::FinalizeNow => "finalize_now",
            Self::Abort => "abort",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "retry" => Ok(Self::Retry),
            "backoff_and_retry" => Ok(Self::BackoffAndRetry),
            "rebuild_and_retry" => Ok(Self::RebuildAndRetry),
            "compress_and_retry" => Ok(Self::CompressAndRetry),
            "shrink_and_retry" => Ok(Self::ShrinkAndRetry),
            "finalize_now" => Ok(Self::FinalizeNow),
            "abort" => Ok(Self::Abort),
            other => Err(format!("invalid ResilienceAction: {other}")),
        }
    }
}

impl fmt::Display for ResilienceAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResilienceDecision {
    pub error_class: ResilienceErrorClass,
    pub action: ResilienceAction,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default)]
    pub backoff_seconds: f64,
    #[serde(default)]
    pub finalization_recommended: bool,
    #[serde(default)]
    pub reason_detail: String,
}

impl ResilienceDecision {
    pub fn validate(&self) -> Result<(), String> {
        if self.backoff_seconds < 0.0 {
            return Err("backoff_seconds must be >= 0".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetryBudgetState {
    pub tokens: f64,
    pub max_tokens: f64,
    pub token_ratio: f64,
    pub suppress_below_ratio: f64,
}

impl RetryBudgetState {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_tokens <= 0.0 {
            return Err("max_tokens must be > 0".into());
        }
        if self.token_ratio < 0.0 {
            return Err("token_ratio must be >= 0".into());
        }
        if !(0.0..=1.0).contains(&self.suppress_below_ratio) {
            return Err("suppress_below_ratio must be between 0 and 1".into());
        }
        Ok(())
    }

    pub fn suppress_threshold(&self) -> f64 {
        self.max_tokens * self.suppress_below_ratio
    }

    pub fn should_suppress_retry(&self) -> bool {
        self.tokens <= self.suppress_threshold()
    }

    pub fn consume_retry(&mut self) {
        self.tokens = (self.tokens - 1.0).max(0.0);
    }

    pub fn deposit_success(&mut self) {
        self.tokens = (self.tokens + self.token_ratio).min(self.max_tokens);
    }

    pub fn full(
        max_tokens: f64,
        token_ratio: f64,
        suppress_below_ratio: f64,
    ) -> Result<Self, String> {
        let state = Self {
            tokens: max_tokens,
            max_tokens,
            token_ratio,
            suppress_below_ratio,
        };
        state.validate()?;
        Ok(state)
    }
}

fn default_method_class() -> String {
    "essential_read".into()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransportCallSpec {
    #[serde(default)]
    pub host_key: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub method: String,
    #[serde(default = "default_method_class")]
    pub method_class: String,
    #[serde(default = "default_true")]
    pub idempotent: bool,
    #[serde(default)]
    pub timeout_ms: i64,
    #[serde(default)]
    pub extra: IndexMap<String, Value>,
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
            extra: IndexMap::new(),
        }
    }
}

impl TransportCallSpec {
    pub fn validate(&self) -> Result<(), String> {
        if self.timeout_ms < 0 {
            return Err("timeout_ms must be >= 0".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct ToolTransportError {
    pub message: String,
    pub retry_after_seconds: Option<f64>,
}

impl ToolTransportError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_after_seconds: None,
        }
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct ToolTransportTimeout(pub ToolTransportError);

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct ToolTransportRetryBudgetExhausted {
    pub message: String,
    pub host_key: String,
    pub method_class: String,
}

impl ToolTransportRetryBudgetExhausted {
    pub const FINALIZATION_RECOMMENDED: bool = true;
}

#[derive(Debug, thiserror::Error)]
pub enum ResilienceError {
    #[error("{0}")]
    Message(String),
}

#[async_trait::async_trait]
pub trait IToolTransport: Send + Sync {
    async fn invoke(&self, spec: TransportCallSpec) -> Result<Value, ResilienceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_class_taxonomy_is_complete() {
        let names: Vec<_> = ResilienceErrorClass::ALL
            .iter()
            .map(|c| c.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "transient_retryable",
                "rate_limited",
                "timeout_rebuild",
                "context_overflow",
                "payload_too_large",
                "deterministic_abort",
                "unknown",
            ]
        );
    }

    #[test]
    fn retryable_set_excludes_compress_shrink_abort() {
        assert!(ResilienceErrorClass::TransientRetryable.is_retryable());
        assert!(ResilienceErrorClass::RateLimited.is_retryable());
        assert!(ResilienceErrorClass::TimeoutRebuild.is_retryable());
        assert!(ResilienceErrorClass::Unknown.is_retryable());
        assert!(!ResilienceErrorClass::ContextOverflow.is_retryable());
        assert!(!ResilienceErrorClass::PayloadTooLarge.is_retryable());
        assert!(!ResilienceErrorClass::DeterministicAbort.is_retryable());
    }

    #[test]
    fn action_set_is_named() {
        let names: Vec<_> = ResilienceAction::ALL.iter().map(|a| a.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "retry",
                "backoff_and_retry",
                "rebuild_and_retry",
                "compress_and_retry",
                "shrink_and_retry",
                "finalize_now",
                "abort",
            ]
        );
    }

    #[test]
    fn decision_rejects_negative_backoff() {
        let d = ResilienceDecision {
            error_class: ResilienceErrorClass::TransientRetryable,
            action: ResilienceAction::BackoffAndRetry,
            retryable: false,
            backoff_seconds: -1.0,
            finalization_recommended: false,
            reason_detail: String::new(),
        };
        assert!(d.validate().is_err());
    }

    #[test]
    fn retry_budget_full_and_floor_and_cap() {
        let b = RetryBudgetState::full(100.0, 0.1, 0.5).unwrap();
        assert_eq!(b.tokens, 100.0);
        assert_eq!(b.suppress_threshold(), 50.0);
        assert!(!b.should_suppress_retry());

        let mut low = RetryBudgetState {
            tokens: 0.5,
            max_tokens: 10.0,
            token_ratio: 0.1,
            suppress_below_ratio: 0.0,
        };
        low.consume_retry();
        assert_eq!(low.tokens, 0.0);
        low.consume_retry();
        assert_eq!(low.tokens, 0.0);

        let mut high = RetryBudgetState {
            tokens: 9.95,
            max_tokens: 10.0,
            token_ratio: 0.1,
            suppress_below_ratio: 0.5,
        };
        high.deposit_success();
        assert_eq!(high.tokens, 10.0);

        assert!(RetryBudgetState::full(0.0, 0.1, 0.5).is_err());
    }

    #[test]
    fn taxonomy_enums_survive_the_wire() {
        for class in ResilienceErrorClass::ALL {
            assert_eq!(ResilienceErrorClass::parse(class.as_str()).unwrap(), class);
            assert_eq!(
                serde_json::to_value(class).unwrap(),
                Value::String(class.as_str().into())
            );
            assert_eq!(class.to_string(), class.as_str());
        }
        for action in ResilienceAction::ALL {
            assert_eq!(ResilienceAction::parse(action.as_str()).unwrap(), action);
            assert_eq!(
                serde_json::to_value(action).unwrap(),
                Value::String(action.as_str().into())
            );
        }
        assert!(ResilienceErrorClass::parse("nope").is_err());
        assert!(ResilienceAction::parse("nope").is_err());
    }

    #[test]
    fn decision_round_trip_keeps_every_field() {
        let decision = ResilienceDecision {
            error_class: ResilienceErrorClass::RateLimited,
            action: ResilienceAction::BackoffAndRetry,
            retryable: true,
            backoff_seconds: 2.5,
            finalization_recommended: false,
            reason_detail: "429 from host".into(),
        };
        decision.validate().unwrap();
        let dump = serde_json::to_value(&decision).unwrap();
        assert_eq!(dump["error_class"], "rate_limited");
        assert_eq!(dump["action"], "backoff_and_retry");
        assert_eq!(dump["backoff_seconds"], 2.5);
        assert_eq!(dump["reason_detail"], "429 from host");
        let rebuilt: ResilienceDecision = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, decision);
    }

    #[test]
    fn transport_spec_defaults_idempotent() {
        let spec = TransportCallSpec::default();
        assert!(spec.idempotent);
        assert_eq!(spec.method_class, "essential_read");
        let bad = TransportCallSpec {
            timeout_ms: -1,
            ..TransportCallSpec::default()
        };
        assert!(bad.validate().is_err());
    }
}
