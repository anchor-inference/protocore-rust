// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure-core type system. Serde structs isomorphic to community Pydantic models.

use indexmap::IndexMap;
use std::collections::HashMap;

use chrono::{DateTime, SubsecRound, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::constants::{
    MAX_DATA_NESTING_DEPTH, MAX_DELEGATE_TASK_CHARS, MAX_ENVELOPE_PAYLOAD_CHARS,
    MAX_TOOL_CALL_ARGUMENT_BYTES,
};
use crate::contracts::attempt_ledger::{AttemptLedger, DeliverableDeclaration};

pub const TERMINAL_TOOL_METADATA_KEY: &str = "protocore.terminal_tool";
pub const TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY: &str = "protocore.count_as_tool_error";
pub const TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY: &str =
    "protocore.consecutive_error_cap_eligible";
pub const PENDING_READS_METADATA_KEY: &str = "protocore.pending_reads";
pub const TERMINAL_TOOL_STATUS_METADATA_KEY: &str = "protocore.terminal_status";
pub const TERMINAL_TOOL_STATUS_COMPLETED: &str = "completed";
pub const PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY: &str = "protocore.partial_assistant_attempt";
pub const SYNTHETIC_RECOVERY_METADATA_KEY: &str = "protocore.synthetic_recovery";
pub const COMPACTION_SUMMARY_METADATA_KEY: &str = "protocore.compaction_summary";
pub const COMPACTION_REFERENCE_METADATA_KEY: &str = "protocore.compaction_reference";
pub const SESSION_HISTORY_SEED_METADATA_KEY: &str = "protocore.session_history_seed";

/// The words the runtime puts in the model's mouth to keep a run moving.
///
/// Each names one recovery, and the value is what a message's metadata
/// carries so a later reader can tell the runtime's own scaffolding from
/// something the model said. Every predicate that asks "did the model answer"
/// excludes a turn carrying one of these.
pub const SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE: &str = "post_tool_empty_nudge";
pub const SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE: &str = "tool_call_truncation_recovery";
pub const SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE: &str = "max_output_token_recovery";
pub const SYNTHETIC_RECOVERY_THINKING_CONTINUE: &str = "thinking_continue_prompt";
pub const SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY: &str = "pre_terminal_self_verify";
pub const SYNTHETIC_RECOVERY_LONGFILE_CONTINUE: &str = "longfile_continue";
pub const SYNTHETIC_RECOVERY_TERMINAL_REPAIR: &str = "terminal_candidate_repair";
pub const SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR: &str = "finalize_prose_gate_repair";
pub const SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY: &str = "pre_dispatch_terminal_verify";
pub const SYNTHETIC_RECOVERY_CIRCUIT_BREAKER: &str = "tool_error_circuit_breaker";
pub const SYNTHETIC_RECOVERY_SANDBOX_DOWN_NUDGE: &str = "sandbox_down_inline_strategy";
pub const SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL: &str = "guaranteed_terminal_scaffold";
pub const SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE: &str = "terminal_tool_nudge";
pub const SYNTHETIC_RECOVERY_LONGFILE_SALVAGE: &str = "longfile_truncation_salvage";
pub const SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL: &str = "longfile_terminal_seal";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

impl MessageRole {
    /// The value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    MaxTurns,
    StopSequence,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    Completed,
    Partial,
    Error,
    Cancelled,
    Incomplete,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentBlockKind {
    Text,
    ToolUse,
    ToolResult,
    Thinking,
    ImageRef,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockVisibility {
    #[serde(rename = "public")]
    Public,
    #[serde(rename = "collapsed")]
    Collapsed,
    #[serde(rename = "hidden")]
    Hidden,
    #[serde(rename = "debug")]
    Debug,
}

impl Default for BlockVisibility {
    fn default() -> Self {
        Self::Public
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvelopeKind {
    Task,
    Control,
    Result,
    Error,
}

impl EnvelopeKind {
    pub const ALL: [Self; 4] = [Self::Task, Self::Control, Self::Result, Self::Error];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Control => "control",
            Self::Result => "result",
            Self::Error => "error",
        }
    }

    pub fn parse(value: &str) -> Result<Self, TypeValidationError> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == value)
            .ok_or_else(|| {
                TypeValidationError::Message(format!("invalid EnvelopeKind: {value}"))
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    UserPromptSubmit,
    SessionStart,
    SessionEnd,
    PreCompact,
    PostCompact,
    FileChanged,
    SubagentStart,
    SubagentStop,
}

fn skip_public_visibility(value: &BlockVisibility) -> bool {
    matches!(value, BlockVisibility::Public)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "skip_public_visibility")]
        visibility: BlockVisibility,
    },
    Thinking {
        text: String,
    },
    #[serde(rename = "image_ref")]
    ImageRef {
        blob_ref: String,
        #[serde(default = "default_png")]
        mime_type: String,
    },
    #[serde(rename = "tool_use")]
    ToolUse {
        tool_call_id: String,
        name: String,
        arguments_json: String,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_call_id: String,
        content: String,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        metadata: IndexMap<String, Value>,
    },
}

fn default_png() -> String {
    "image/png".into()
}

impl ContentBlock {
    pub fn text_block(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            visibility: BlockVisibility::Public,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    #[serde(default = "text_kind")]
    pub kind: ContentBlockKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "skip_public_visibility")]
    pub visibility: BlockVisibility,
}

fn text_kind() -> ContentBlockKind {
    ContentBlockKind::Text
}

impl TextBlock {
    pub fn new(text: impl Into<String>, visibility: BlockVisibility) -> Self {
        Self {
            kind: ContentBlockKind::Text,
            text: text.into(),
            visibility,
        }
    }

    pub fn model_dump(&self) -> Result<Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThinkingBlock {
    #[serde(default = "thinking_kind")]
    pub kind: ContentBlockKind,
    pub text: String,
}

fn thinking_kind() -> ContentBlockKind {
    ContentBlockKind::Thinking
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageRefBlock {
    #[serde(default = "image_kind")]
    pub kind: ContentBlockKind,
    pub blob_ref: String,
    #[serde(default = "default_png")]
    pub mime_type: String,
}

fn image_kind() -> ContentBlockKind {
    ContentBlockKind::ImageRef
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultBlock {
    #[serde(default = "tool_result_kind")]
    pub kind: ContentBlockKind,
    pub tool_call_id: String,
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
}

fn tool_result_kind() -> ContentBlockKind {
    ContentBlockKind::ToolResult
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: MessageRole,
    #[serde(default)]
    pub content_blocks: Vec<ContentBlock>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
}

/// Read the clock at the resolution a timestamp is written at.
///
/// The reference implementation stamps these fields from a clock whose
/// resolution is a microsecond, and its dump prints exactly what it stamped. A
/// finer reading here would put extra digits in the same field, so a host
/// byte-comparing a dump — or hashing one — would see a difference that is not
/// there. Truncating at the source also keeps a stamp equal to itself after it
/// has been through a Python `datetime`, which carries the same resolution.
pub fn utc_now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

#[derive(Debug, thiserror::Error)]
pub enum TypeValidationError {
    #[error("{0}")]
    Message(String),
}

fn scan_non_finite(value: &Value, field: &str, path: &str, depth: usize) -> Result<(), TypeValidationError> {
    if depth >= MAX_DATA_NESTING_DEPTH {
        return Err(TypeValidationError::Message(format!(
            "{field} is nested deeper than {MAX_DATA_NESTING_DEPTH} levels — gave up at {path}"
        )));
    }
    match value {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return Err(TypeValidationError::Message(format!(
                        "{field} may not contain non-finite floats (nan/inf/-inf) — found {f} at {path}"
                    )));
                }
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                scan_non_finite(v, field, &format!("{path}.{k}"), depth + 1)?;
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                scan_non_finite(v, field, &format!("{path}[{i}]"), depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl Message {
    pub fn new(role: MessageRole, content_blocks: Vec<ContentBlock>) -> Result<Self, TypeValidationError> {
        let msg = Self {
            role,
            content_blocks,
            reasoning_content: None,
            created_at: utc_now(),
            metadata: IndexMap::new(),
        };
        msg.validate()?;
        Ok(msg)
    }

    pub fn text(&self) -> String {
        self.content_blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    pub fn validate(&self) -> Result<(), TypeValidationError> {
        if matches!(self.role, MessageRole::System | MessageRole::User) && self.content_blocks.len() > 1
        {
            return Err(TypeValidationError::Message(format!(
                "role={:?} permits at most one content block",
                self.role
            )));
        }
        if self.reasoning_content.is_some() && self.role != MessageRole::Assistant {
            return Err(TypeValidationError::Message(format!(
                "reasoning_content is only valid on assistant messages, got role={:?}",
                self.role
            )));
        }
        for (k, v) in &self.metadata {
            scan_non_finite(v, "Message.metadata", &format!("Message.metadata.{k}"), 1)?;
        }
        Ok(())
    }

    pub fn model_dump(&self) -> Result<Value, serde_json::Error> {
        serde_json::to_value(self)
    }

    pub fn model_dump_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn model_validate(value: Value) -> Result<Self, TypeValidationError> {
        let msg: Self = serde_json::from_value(value)
            .map_err(|e| TypeValidationError::Message(e.to_string()))?;
        msg.validate()?;
        Ok(msg)
    }

    pub fn model_validate_json(text: &str) -> Result<Self, TypeValidationError> {
        let msg: Self = serde_json::from_str(text)
            .map_err(|e| TypeValidationError::Message(e.to_string()))?;
        msg.validate()?;
        Ok(msg)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    #[serde(default = "new_id")]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: IndexMap<String, Value>,
    #[serde(default)]
    pub truncated_by_output_cap: bool,
    #[serde(default)]
    pub args_partial_truncated: bool,
}

fn new_id() -> String {
    Uuid::new_v4().to_string()
}

impl ToolCall {
    pub fn model_dump_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
    pub fn model_validate_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
    #[serde(default)]
    pub evidence_records: Vec<Value>,
}

impl ToolResult {
    pub fn model_dump_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
    pub fn model_validate_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolUseBlock {
    #[serde(default = "tool_use_kind")]
    pub kind: ContentBlockKind,
    pub tool_call_id: String,
    pub name: String,
    pub arguments_json: String,
}

fn tool_use_kind() -> ContentBlockKind {
    ContentBlockKind::ToolUse
}

impl ToolUseBlock {
    pub fn new(
        tool_call_id: impl Into<String>,
        name: impl Into<String>,
        arguments_json: impl Into<String>,
    ) -> Result<Self, TypeValidationError> {
        let arguments_json = arguments_json.into();
        if arguments_json.len() > MAX_TOOL_CALL_ARGUMENT_BYTES {
            return Err(TypeValidationError::Message(format!(
                "tool-call arguments exceed {MAX_TOOL_CALL_ARGUMENT_BYTES} bytes"
            )));
        }
        Ok(Self {
            kind: ContentBlockKind::ToolUse,
            tool_call_id: tool_call_id.into(),
            name: name.into(),
            arguments_json,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(default = "new_id")]
    pub id: String,
    pub run_id: String,
    pub name: String,
    #[serde(default)]
    pub payload: IndexMap<String, Value>,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
}

impl Event {
    pub fn model_dump_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
    pub fn model_validate_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEnvelope {
    #[serde(default = "new_id")]
    pub id: String,
    pub kind: EnvelopeKind,
    pub payload: String,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
}

impl AgentEnvelope {
    pub fn new(kind: EnvelopeKind, payload: String) -> Result<Self, TypeValidationError> {
        let envelope = Self {
            id: new_id(),
            kind,
            payload,
            created_at: utc_now(),
            metadata: IndexMap::new(),
        };
        envelope.validate()?;
        Ok(envelope)
    }

    pub fn validate(&self) -> Result<(), TypeValidationError> {
        if self.payload.chars().count() > MAX_ENVELOPE_PAYLOAD_CHARS {
            return Err(TypeValidationError::Message(format!(
                "envelope payload exceeds {MAX_ENVELOPE_PAYLOAD_CHARS} chars"
            )));
        }
        Ok(())
    }

    pub fn model_dump_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn model_validate_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub tenant_id: String,
    pub session_id: String,
    #[serde(default = "queued")]
    pub status: RunStatus,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "utc_now")]
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub detail_blob_ref: Option<String>,
}

fn queued() -> RunStatus {
    RunStatus::Queued
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunState {
    pub run_id: String,
    pub tenant_id: String,
    pub status: RunStatus,
    #[serde(default)]
    pub current_turn: i64,
    #[serde(default)]
    pub total_tokens_in: i64,
    #[serde(default)]
    pub total_tokens_out: i64,
    #[serde(default)]
    pub last_event_id: Option<String>,
    #[serde(default = "utc_now")]
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub tenant_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "utc_now")]
    pub last_message_at: DateTime<Utc>,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Todo {
    #[serde(default = "new_id")]
    pub id: String,
    pub content: String,
    #[serde(default = "todo_pending")]
    pub status: TodoStatus,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
}

fn todo_pending() -> TodoStatus {
    TodoStatus::Pending
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillManifest {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub bundle_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentDef {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    #[serde(default)]
    pub tool_whitelist: Vec<String>,
    #[serde(default)]
    pub pinned_tools: Vec<String>,
    #[serde(default)]
    pub blocked_tools: Vec<String>,
    #[serde(default)]
    pub tool_call_soft_caps: HashMap<String, i64>,
    #[serde(default)]
    pub skill_whitelist: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentResult {
    pub subagent_id: String,
    pub parent_run_id: String,
    pub output: String,
    pub success: bool,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
    #[serde(default)]
    pub declared_deliverables: Vec<DeliverableDeclaration>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlobMetadata {
    #[serde(rename = "ref")]
    pub blob_ref: String,
    pub tenant_id: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    #[serde(default = "utc_now")]
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolPrecondition {
    pub tool: String,
    #[serde(default = "one")]
    pub calls: i64,
}

fn one() -> i64 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolParameterSchema {
    #[serde(default = "object_type")]
    pub r#type: String,
    #[serde(default)]
    pub properties: IndexMap<String, Value>,
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub additional_properties: Option<bool>,
    #[serde(default)]
    pub chunkable_content_mutation: Option<bool>,
}

fn object_type() -> String {
    "object".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: ToolParameterSchema,
    #[serde(default)]
    pub preconditions: Option<Vec<String>>,
    #[serde(default)]
    pub path_fields: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubagentTask {
    pub subagent_id: String,
    pub parent_run_id: String,
    pub task_prompt: String,
}

impl SubagentTask {
    pub fn new(
        subagent_id: impl Into<String>,
        parent_run_id: impl Into<String>,
        task_prompt: impl Into<String>,
    ) -> Result<Self, TypeValidationError> {
        let task_prompt = task_prompt.into();
        if task_prompt.chars().count() > MAX_DELEGATE_TASK_CHARS {
            return Err(TypeValidationError::Message(format!(
                "task_prompt exceeds {MAX_DELEGATE_TASK_CHARS} chars"
            )));
        }
        Ok(Self {
            subagent_id: subagent_id.into(),
            parent_run_id: parent_run_id.into(),
            task_prompt,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionSourceRef {
    pub blob_ref: String,
    pub original_tokens: i64,
    pub sha256: String,
    #[serde(default = "tool_result_label")]
    pub label: String,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub preview: String,
}

fn tool_result_label() -> String {
    "tool_result".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LLMCallRecord {
    #[serde(default = "new_id")]
    pub call_id: String,
    pub model: String,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub stop_reason: Option<StopReason>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub tool_call_id: String,
    pub name: String,
    pub arguments_json: String,
    pub success: bool,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub run_id: String,
    pub status: RunStatus,
    #[serde(default)]
    pub events: Vec<Event>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallRecord>,
    #[serde(default)]
    pub llm_calls: Vec<LLMCallRecord>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub subagent_runs: Vec<SubagentResult>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    #[serde(default)]
    pub attempt_ledger: Option<AttemptLedger>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_round_trip_latin() {
        let original = Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::text_block("Hello world")],
        )
        .unwrap();
        let blob = original.model_dump_json().unwrap();
        let rebuilt = Message::model_validate_json(&blob).unwrap();
        assert_eq!(rebuilt.role, original.role);
        assert_eq!(rebuilt.text(), "Hello world");
    }

    #[test]
    fn message_round_trip_cyrillic() {
        let original = Message::new(
            MessageRole::User,
            vec![ContentBlock::text_block("Привет, мир")],
        )
        .unwrap();
        let dump = original.model_dump().unwrap();
        let blob_ascii = serde_json::to_string(&dump).unwrap();
        assert!(blob_ascii.contains("\\u041f") || blob_ascii.contains("Привет"));
        let rebuilt = Message::model_validate_json(&blob_ascii).unwrap();
        assert_eq!(rebuilt.text(), "Привет, мир");
    }

    #[test]
    fn tool_use_cap() {
        let huge = "x".repeat(MAX_TOOL_CALL_ARGUMENT_BYTES + 1);
        assert!(ToolUseBlock::new("t1", "Bash", huge).is_err());
        let at_cap = "x".repeat(MAX_TOOL_CALL_ARGUMENT_BYTES);
        assert!(ToolUseBlock::new("t1", "Write", at_cap).is_ok());
    }

    #[test]
    fn user_at_most_one_block() {
        let err = Message::new(
            MessageRole::User,
            vec![
                ContentBlock::text_block("a"),
                ContentBlock::text_block("b"),
            ],
        );
        assert!(err.is_err());
    }

    #[test]
    fn reasoning_rejected_on_user() {
        let mut msg = Message::new(MessageRole::User, vec![ContentBlock::text_block("hi")]).unwrap();
        msg.reasoning_content = Some("nope".into());
        assert!(msg.validate().is_err());
    }

    #[test]
    fn tool_call_round_trip() {
        let mut arguments = IndexMap::new();
        arguments.insert("command".into(), Value::String("ls".into()));
        let call = ToolCall {
            id: "fixed".into(),
            name: "Bash".into(),
            arguments,
            truncated_by_output_cap: false,
            args_partial_truncated: false,
        };
        let rebuilt = ToolCall::model_validate_json(&call.model_dump_json().unwrap()).unwrap();
        assert_eq!(rebuilt.name, "Bash");
        assert_eq!(rebuilt.arguments["command"], "ls");
    }

    #[test]
    fn public_text_block_omits_visibility() {
        let block = ContentBlock::text_block("durable hello");
        let dump = serde_json::to_value(&block).unwrap();
        assert_eq!(
            dump,
            serde_json::json!({"kind": "text", "text": "durable hello"})
        );
    }

    #[test]
    fn run_status_incomplete() {
        let status: RunStatus = serde_json::from_str("\"incomplete\"").unwrap();
        assert_eq!(status, RunStatus::Incomplete);
    }

    #[test]
    fn envelope_cap() {
        let payload = "x".repeat(MAX_ENVELOPE_PAYLOAD_CHARS + 1);
        assert!(AgentEnvelope::new(EnvelopeKind::Task, payload).is_err());
    }

    #[test]
    fn envelope_kind_wire_values() {
        let names: Vec<_> = EnvelopeKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(names, vec!["task", "control", "result", "error"]);
        for kind in EnvelopeKind::ALL {
            assert_eq!(EnvelopeKind::parse(kind.as_str()).unwrap(), kind);
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                Value::String(kind.as_str().into())
            );
        }
        assert!(EnvelopeKind::parse("nope").is_err());
    }

    #[test]
    fn envelope_round_trip_keeps_every_field() {
        let mut metadata = IndexMap::new();
        metadata.insert("origin".into(), Value::String("chat".into()));
        let envelope = AgentEnvelope {
            id: "fixed-id".into(),
            kind: EnvelopeKind::Result,
            payload: "hello".into(),
            created_at: DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
                .unwrap()
                .with_timezone(&Utc),
            metadata,
        };
        envelope.validate().unwrap();
        let dump = serde_json::to_value(&envelope).unwrap();
        assert_eq!(dump["id"], "fixed-id");
        assert_eq!(dump["kind"], "result");
        assert_eq!(dump["payload"], "hello");
        assert_eq!(dump["metadata"]["origin"], "chat");
        let rebuilt = AgentEnvelope::model_validate_json(&envelope.model_dump_json().unwrap())
            .unwrap();
        assert_eq!(rebuilt, envelope);
    }

    #[test]
    fn envelope_validate_enforces_payload_cap() {
        let mut envelope = AgentEnvelope::new(EnvelopeKind::Task, "ok".into()).unwrap();
        assert!(envelope.validate().is_ok());
        envelope.payload = "x".repeat(MAX_ENVELOPE_PAYLOAD_CHARS + 1);
        assert!(envelope.validate().is_err());
    }

    #[test]
    fn tool_call_truncation_flags_round_trip() {
        let call = ToolCall {
            id: "call-1".into(),
            name: "Write".into(),
            arguments: IndexMap::new(),
            truncated_by_output_cap: true,
            args_partial_truncated: true,
        };
        let dump = serde_json::to_value(&call).unwrap();
        assert_eq!(dump["truncated_by_output_cap"], Value::Bool(true));
        assert_eq!(dump["args_partial_truncated"], Value::Bool(true));
        let rebuilt = ToolCall::model_validate_json(&call.model_dump_json().unwrap()).unwrap();
        assert_eq!(rebuilt, call);
    }

    #[test]
    fn tool_call_flags_default_to_false() {
        let call: ToolCall = serde_json::from_str(r#"{"name":"Read"}"#).unwrap();
        assert!(!call.truncated_by_output_cap);
        assert!(!call.args_partial_truncated);
        assert!(!call.id.is_empty());
    }

    #[test]
    fn tool_result_round_trip_keeps_every_field() {
        let mut metadata = IndexMap::new();
        metadata.insert("exit_code".into(), Value::from(0));
        let result = ToolResult {
            tool_call_id: "call-1".into(),
            content: "output".into(),
            is_error: true,
            metadata,
            evidence_records: vec![],
        };
        let dump = serde_json::to_value(&result).unwrap();
        assert_eq!(dump["tool_call_id"], "call-1");
        assert_eq!(dump["content"], "output");
        assert_eq!(dump["is_error"], Value::Bool(true));
        assert_eq!(dump["metadata"]["exit_code"], 0);
        assert_eq!(dump["evidence_records"], Value::Array(vec![]));
        let rebuilt = ToolResult::model_validate_json(&result.model_dump_json().unwrap()).unwrap();
        assert_eq!(rebuilt, result);
    }

    #[test]
    fn tool_result_defaults_match_declaration() {
        let result: ToolResult =
            serde_json::from_str(r#"{"tool_call_id":"c","content":"out"}"#).unwrap();
        assert!(!result.is_error);
        assert!(result.metadata.is_empty());
        assert!(result.evidence_records.is_empty());
    }

    #[test]
    fn tool_blocks_dump_their_kind() {
        let use_block = ToolUseBlock::new("call-1", "Bash", "{}").unwrap();
        assert_eq!(use_block.kind, ContentBlockKind::ToolUse);
        assert_eq!(
            serde_json::to_value(&use_block).unwrap()["kind"],
            "tool_use"
        );

        let result_block = ToolResultBlock {
            kind: ContentBlockKind::ToolResult,
            tool_call_id: "call-1".into(),
            content: "out".into(),
            is_error: false,
            metadata: IndexMap::new(),
        };
        let dump = serde_json::to_value(&result_block).unwrap();
        assert_eq!(dump["kind"], "tool_result");
        assert_eq!(dump["is_error"], Value::Bool(false));
        let rebuilt: ToolResultBlock = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, result_block);
    }

    #[test]
    fn tool_parameter_schema_dumps_its_optional_flags() {
        let schema = ToolParameterSchema {
            r#type: "object".into(),
            properties: IndexMap::new(),
            required: vec![],
            additional_properties: None,
            chunkable_content_mutation: None,
        };
        let dump = serde_json::to_value(&schema).unwrap();
        assert_eq!(dump["type"], "object");
        assert_eq!(dump["additional_properties"], Value::Null);
        assert_eq!(dump["chunkable_content_mutation"], Value::Null);

        let strict = ToolParameterSchema {
            additional_properties: Some(false),
            chunkable_content_mutation: Some(true),
            required: vec!["content".into()],
            ..schema
        };
        let dump = serde_json::to_value(&strict).unwrap();
        assert_eq!(dump["additional_properties"], Value::Bool(false));
        assert_eq!(dump["chunkable_content_mutation"], Value::Bool(true));
        let rebuilt: ToolParameterSchema = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, strict);
    }

    #[test]
    fn tool_definition_round_trip_keeps_every_field() {
        let definition = ToolDefinition {
            name: "Write".into(),
            description: "write a file".into(),
            parameters: ToolParameterSchema {
                r#type: "object".into(),
                properties: IndexMap::new(),
                required: vec!["path".into()],
                additional_properties: Some(false),
                chunkable_content_mutation: Some(true),
            },
            preconditions: Some(vec!["Read".into()]),
            path_fields: Some(vec!["path".into()]),
        };
        let dump = serde_json::to_value(&definition).unwrap();
        assert_eq!(dump["name"], "Write");
        assert_eq!(dump["preconditions"][0], "Read");
        assert_eq!(dump["path_fields"][0], "path");
        let rebuilt: ToolDefinition = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, definition);

        let bare: ToolDefinition = serde_json::from_str(
            r#"{"name":"Read","description":"d","parameters":{}}"#,
        )
        .unwrap();
        assert_eq!(bare.preconditions, None);
        assert_eq!(bare.path_fields, None);
        assert_eq!(bare.parameters.r#type, "object");
    }

    #[test]
    fn event_round_trip_keeps_every_field() {
        let mut payload = IndexMap::new();
        payload.insert("delta".into(), Value::String("hi".into()));
        let event = Event {
            id: "ev-1".into(),
            run_id: "run-1".into(),
            name: "text_delta".into(),
            payload,
            created_at: utc_now(),
        };
        let rebuilt = Event::model_validate_json(&event.model_dump_json().unwrap()).unwrap();
        assert_eq!(rebuilt.id, "ev-1");
        assert_eq!(rebuilt.run_id, "run-1");
        assert_eq!(rebuilt.name, "text_delta");
        assert_eq!(rebuilt.payload["delta"], "hi");
    }
}
