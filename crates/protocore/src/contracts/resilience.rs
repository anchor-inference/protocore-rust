// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Resilience decision types and transport trait.
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResilienceErrorClass { Timeout, RateLimit, Unavailable, Compress, Shrink, Abort, Other }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResilienceAction { Retry, Compress, Shrink, Abort, Succeed }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResilienceDecision { pub action: ResilienceAction, #[serde(default)] pub backoff_seconds: f64 }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetryBudgetState { pub remaining: i64, pub max_tokens: i64 }
impl RetryBudgetState {
    pub fn full(max_tokens: i64) -> Self { Self { remaining: max_tokens, max_tokens } }
    pub fn consume_retry(&mut self) { self.remaining = (self.remaining - 1).max(0); }
    pub fn deposit_success(&mut self) { self.remaining = (self.remaining + 1).min(self.max_tokens); }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TransportCallSpec { #[serde(default)] pub timeout_ms: i64, #[serde(default)] pub idempotent: bool }
#[derive(Debug, thiserror::Error)]
pub enum ResilienceError { #[error("{0}")] Message(String) }
#[async_trait::async_trait]
pub trait IToolTransport: Send + Sync {}
