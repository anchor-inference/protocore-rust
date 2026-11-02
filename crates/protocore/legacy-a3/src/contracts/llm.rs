// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! LLM request/response types and provider trait.

use indexmap::IndexMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contracts::types::{Message, StopReason, ToolDefinition};

#[derive(Debug, thiserror::Error)]
pub enum LLMError {
    #[error("{0}")]
    Message(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LLMRequest {
    pub model: String,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: i64,
    #[serde(default = "default_temperature")]
    pub temperature: f64,
    #[serde(default)]
    pub extra: IndexMap<String, Value>,
    #[serde(default)]
    pub observability: Option<LLMObservabilityContext>,
}

fn default_max_tokens() -> i64 {
    4096
}
fn default_temperature() -> f64 {
    0.7
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LLMResponseUsage {
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub cache_read_tokens: i64,
    #[serde(default)]
    pub cache_read_input_tokens: Option<i64>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<i64>,
    #[serde(default)]
    pub cached_tokens: Option<i64>,
    #[serde(default)]
    pub response_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LLMStreamEvent {
    pub name: String,
    #[serde(default)]
    pub payload: IndexMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderDeltaKind {
    Text,
    Thinking,
    Progress,
    ToolUseStart,
    ToolUseInput,
    ToolUseStop,
    Finish,
    Usage,
}

impl ProviderDeltaKind {
    pub const ALL: [Self; 8] = [
        Self::Text,
        Self::Thinking,
        Self::Progress,
        Self::ToolUseStart,
        Self::ToolUseInput,
        Self::ToolUseStop,
        Self::Finish,
        Self::Usage,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Thinking => "thinking",
            Self::Progress => "progress",
            Self::ToolUseStart => "tool_use_start",
            Self::ToolUseInput => "tool_use_input",
            Self::ToolUseStop => "tool_use_stop",
            Self::Finish => "finish",
            Self::Usage => "usage",
        }
    }
    pub fn parse(value: &str) -> Result<Self, String> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.as_str() == value)
            .ok_or_else(|| format!("invalid ProviderDeltaKind: {value}"))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    pub tool_input_final: Option<IndexMap<String, Value>>,
    #[serde(default)]
    pub finish_reason: Option<String>,
    #[serde(default)]
    pub usage: Option<IndexMap<String, Value>>,
    #[serde(default)]
    pub is_block_end: bool,
    #[serde(default)]
    pub truncated_by_output_cap: bool,
    #[serde(default)]
    pub args_partial_truncated: bool,
}

impl Default for ProviderDelta {
    /// A delta carrying nothing but its kind.
    ///
    /// Every field beyond the kind is optional at the wire, so a translation
    /// that only sets the two or three a given event carries reads as what it
    /// is rather than as a list of nulls.
    fn default() -> Self {
        Self {
            kind: ProviderDeltaKind::Text,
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LLMResponse {
    pub message: Message,
    pub stop_reason: StopReason,
    #[serde(default)]
    pub usage: LLMResponseUsage,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CacheBreakpoint {
    pub message_index: i64,
    pub cache_control_type: String,
    pub rationale: String,
}

#[async_trait::async_trait]
pub trait ILLMProvider: Send + Sync {
    async fn complete_structured(
        &self,
        request: LLMRequest,
        response_schema: Value,
    ) -> Result<LLMResponse, LLMError>;
    async fn complete_text(&self, request: LLMRequest) -> Result<LLMResponse, LLMError>;
    fn count_tokens(&self, text: &str, model: Option<&str>) -> i64;
}

#[async_trait::async_trait]
pub trait IProviderChain: Send + Sync {
    fn remaining(&self) -> usize;
    async fn advance(&mut self) -> Result<(), LLMError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_delta_kind_wire_values() {
        let names: Vec<_> = ProviderDeltaKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "text",
                "thinking",
                "progress",
                "tool_use_start",
                "tool_use_input",
                "tool_use_stop",
                "finish",
                "usage",
            ]
        );
        for kind in ProviderDeltaKind::ALL {
            assert_eq!(ProviderDeltaKind::parse(kind.as_str()).unwrap(), kind);
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                Value::String(kind.as_str().into())
            );
        }
        assert!(ProviderDeltaKind::parse("nope").is_err());
    }

    #[test]
    fn provider_delta_round_trip_keeps_every_field() {
        let mut final_args = IndexMap::new();
        final_args.insert("path".to_string(), Value::String("a.txt".into()));
        let delta = ProviderDelta {
            kind: ProviderDeltaKind::ToolUseStop,
            content: Some("chunk".into()),
            tool_call_id: Some("call-1".into()),
            tool_name: Some("Write".into()),
            tool_input_delta: Some("{\"pa".into()),
            tool_input_final: Some(final_args),
            finish_reason: Some("length".into()),
            usage: None,
            is_block_end: true,
            truncated_by_output_cap: true,
            args_partial_truncated: true,
        };
        let dump = serde_json::to_value(&delta).unwrap();
        assert_eq!(dump["kind"], "tool_use_stop");
        assert_eq!(dump["tool_input_final"]["path"], "a.txt");
        assert_eq!(dump["truncated_by_output_cap"], Value::Bool(true));
        let rebuilt: ProviderDelta = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, delta);
    }
}
