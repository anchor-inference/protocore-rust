// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! LLM request/response types and provider trait.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
#[derive(Debug, thiserror::Error)]
pub enum LLMError { #[error("{0}")] Message(String) }
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LLMContextWindowExceeded(pub String);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LLMRateLimitError(pub String);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderDeltaKind { Text, Thinking, ToolCall, Usage, Error }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LLMResponseUsage {
    #[serde(default)] pub input_tokens: i64,
    #[serde(default)] pub output_tokens: i64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LLMRequest {
    #[serde(default)] pub messages: Vec<Value>,
    #[serde(default)] pub tools: Vec<Value>,
    #[serde(default)] pub extra: HashMap<String, Value>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LLMResponse { #[serde(default)] pub text: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LLMObservabilityContext { #[serde(default)] pub run_id: String }
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderDelta { pub kind: ProviderDeltaKind, #[serde(default)] pub text: String }
#[async_trait::async_trait]
pub trait ILLMProvider: Send + Sync {
    async fn complete(&self, request: LLMRequest) -> Result<LLMResponse, LLMError>;
}
