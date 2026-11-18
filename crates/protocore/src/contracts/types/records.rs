// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tool calls and results, run records and the other models of
//! protocore/contracts/types.py @ 5e0f073 that are not content blocks.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::blocks::ToolResultImage;
use super::lax;
use super::{
    ContractModel, EnvelopeKind, RunStatus, StopReason, Timestamp, TodoStatus, new_uuid,
    reject_runaway_nesting,
};
use crate::constants::{
    MAX_ARTIFACTS, MAX_DELEGATE_TASK_CHARS, MAX_ENVELOPE_PAYLOAD_CHARS, MAX_LLM_CALL_DETAILS,
    MAX_REPORT_EVENTS, MAX_SUBAGENT_RUNS, MAX_TOOL_CALL_ARGUMENT_BYTES, MAX_TOOL_CALL_DETAILS,
    MAX_WARNINGS,
};
use crate::contracts::attempt_ledger::{AttemptLedger, DeliverableDeclaration};
use crate::contracts::evidence::EvidenceRecord;

/// The only `type` a tool's parameter schema has.
pub const TOOL_PARAMETER_SCHEMA_TYPE: &str = "object";
/// `CompactionSourceRef.label` when nothing else is named.
pub const DEFAULT_COMPACTION_LABEL: &str = "tool_result";

fn default_compaction_label() -> String {
    DEFAULT_COMPACTION_LABEL.to_owned()
}

fn default_one() -> i64 {
    1
}

/// A tool invocation the model emitted, handed to the tool.
///
/// `arguments` is a JSON object. A model's argument text is read into it by
/// a reader compatible with `json.loads` (a `NaN` or an infinity becomes
/// `null`, a lone surrogate U+FFFD): that is the value the reference's JSON
/// dump of the call carries, and the one a Rust value can hold.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    #[serde(default = "new_uuid")]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// The provider ended the turn on its output cap while these arguments
    /// were still streaming.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub truncated_by_output_cap: bool,
    /// The stream ended with these arguments incomplete, whatever the finish reason.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub args_partial_truncated: bool,
}

impl ToolCall {
    /// A call with a fresh id.
    pub fn new(name: impl Into<String>, arguments: Map<String, Value>) -> Self {
        Self {
            id: new_uuid(),
            name: name.into(),
            arguments,
            truncated_by_output_cap: false,
            args_partial_truncated: false,
        }
    }
}

impl ContractModel for ToolCall {}

/// The canonical value one tool invocation produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub content: String,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub is_error: bool,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// Typed evidence a successful tool observed. The reference accepts only
    /// `EvidenceRecord` instances here, so JSON input cannot carry any.
    #[serde(default, skip_deserializing)]
    pub evidence_records: Vec<EvidenceRecord>,
    /// How many `evidence_records` a JSON input carried: none can be read,
    /// and the model's own check refuses them after it has refused an error
    /// result that carries any (the reference's order).
    #[serde(
        rename = "evidence_records",
        default,
        skip_serializing,
        deserialize_with = "count_json_evidence"
    )]
    pub evidence_given: usize,
    #[serde(default)]
    pub model_projection: Option<String>,
    #[serde(default)]
    pub ui_payload: Option<Map<String, Value>>,
    #[serde(default)]
    pub canonical_ref: Option<String>,
    #[serde(default)]
    pub images: Vec<ToolResultImage>,
    #[serde(default)]
    pub path: Option<String>,
}

fn count_json_evidence<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<usize, D::Error> {
    Ok(Vec::<Value>::deserialize(deserializer)?.len())
}

impl ToolResult {
    pub fn new(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: tool_call_id.into(),
            content: content.into(),
            is_error: false,
            metadata: Map::new(),
            evidence_records: Vec::new(),
            evidence_given: 0,
            model_projection: None,
            ui_payload: None,
            canonical_ref: None,
            images: Vec::new(),
            path: None,
        }
    }

    /// The text the transcript carries for this result.
    pub fn model_content(&self) -> &str {
        self.model_projection.as_deref().unwrap_or(&self.content)
    }
}

impl ContractModel for ToolResult {
    fn validate(&self) -> Result<(), String> {
        crate::contracts::types::cap_tool_image_count(self.images.len(), "ToolResult.images")?;
        self.images.iter().try_for_each(ContractModel::validate)?;
        if let Some(payload) = &self.ui_payload {
            reject_runaway_nesting(payload, "ToolResult.ui_payload")?;
        }
        if self.is_error && (!self.evidence_records.is_empty() || self.evidence_given > 0) {
            return Err("an error ToolResult must not contain evidence records".into());
        }
        if self.evidence_given > 0 {
            return Err("ToolResult evidence_records must contain EvidenceRecord values".into());
        }
        self.evidence_records
            .iter()
            .try_for_each(ContractModel::validate)
    }
}

/// One tool a run must call before the agent is free to answer.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolPrecondition {
    pub tool: String,
    #[serde(default = "default_one", deserialize_with = "lax::int")]
    pub calls: i64,
}

impl ContractModel for ToolPrecondition {
    fn validate(&self) -> Result<(), String> {
        if self.calls < 1 {
            return Err("calls: Input should be greater than or equal to 1".into());
        }
        Ok(())
    }
}

/// In-flight event envelope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(default = "new_uuid")]
    pub id: String,
    pub run_id: String,
    pub name: String,
    #[serde(default)]
    pub payload: Map<String, Value>,
    #[serde(default = "Timestamp::now_utc")]
    pub created_at: Timestamp,
}

impl ContractModel for Event {
    fn validate(&self) -> Result<(), String> {
        reject_runaway_nesting(&self.payload, "Event.payload")
    }
}

/// Persistent run record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub tenant_id: String,
    pub session_id: String,
    #[serde(default = "queued")]
    pub status: RunStatus,
    #[serde(default = "Timestamp::now_utc")]
    pub created_at: Timestamp,
    #[serde(default = "Timestamp::now_utc")]
    pub updated_at: Timestamp,
    #[serde(default)]
    pub detail_blob_ref: Option<String>,
}

fn queued() -> RunStatus {
    RunStatus::Queued
}

impl ContractModel for Run {}

/// Ephemeral run state (mutable in the reference).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunState {
    pub run_id: String,
    pub tenant_id: String,
    pub status: RunStatus,
    #[serde(default, deserialize_with = "lax::int")]
    pub current_turn: i64,
    #[serde(default, deserialize_with = "lax::int")]
    pub total_tokens_in: i64,
    #[serde(default, deserialize_with = "lax::int")]
    pub total_tokens_out: i64,
    #[serde(default)]
    pub last_event_id: Option<String>,
    #[serde(default = "Timestamp::now_utc")]
    pub started_at: Timestamp,
}

impl ContractModel for RunState {}

/// User conversation session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub tenant_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default = "Timestamp::now_utc")]
    pub created_at: Timestamp,
    #[serde(default = "Timestamp::now_utc")]
    pub last_message_at: Timestamp,
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

impl ContractModel for Session {}

/// One todo item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Todo {
    #[serde(default = "new_uuid")]
    pub id: String,
    pub content: String,
    #[serde(default = "pending")]
    pub status: TodoStatus,
    #[serde(default = "Timestamp::now_utc")]
    pub created_at: Timestamp,
}

fn pending() -> TodoStatus {
    TodoStatus::Pending
}

impl ContractModel for Todo {}

/// Front matter and body description of a skill.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SkillManifest {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub bundle_ref: Option<String>,
}

impl SkillManifest {
    /// A manifest with no tenant and no bundle.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            description: description.into(),
            tenant_id: None,
            bundle_ref: None,
        }
    }
}

impl ContractModel for SkillManifest {}

/// A subagent registry entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    #[serde(default, deserialize_with = "lax::int_map")]
    pub tool_call_soft_caps: IndexMap<String, i64>,
    #[serde(default)]
    pub skill_whitelist: Vec<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default, deserialize_with = "lax::int")]
    pub max_turns: i64,
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub timeout_seconds: Option<f64>,
    #[serde(default)]
    pub permission_mode: String,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub background: bool,
}

impl ContractModel for SubagentDef {}

/// The result of a synchronous subagent dispatch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentResult {
    pub subagent_id: String,
    pub parent_run_id: String,
    pub output: String,
    #[serde(deserialize_with = "lax::boolean")]
    pub success: bool,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// What the subagent claims it produced; verified independently.
    #[serde(default)]
    pub declared_deliverables: Vec<DeliverableDeclaration>,
}

impl ContractModel for SubagentResult {
    fn validate(&self) -> Result<(), String> {
        self.declared_deliverables
            .iter()
            .try_for_each(DeliverableDeclaration::validate)
    }
}

/// A blob index entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlobMetadata {
    #[serde(rename = "ref")]
    pub reference: String,
    pub tenant_id: String,
    pub content_type: String,
    #[serde(deserialize_with = "lax::int")]
    pub size_bytes: i64,
    pub sha256: String,
    #[serde(default = "Timestamp::now_utc")]
    pub created_at: Timestamp,
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

impl ContractModel for BlobMetadata {}

/// The single ingress contract for cross-component messaging.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentEnvelope {
    #[serde(default = "new_uuid")]
    pub id: String,
    pub kind: EnvelopeKind,
    pub payload: String,
    #[serde(default = "Timestamp::now_utc")]
    pub created_at: Timestamp,
    #[serde(default)]
    pub metadata: Map<String, Value>,
}

/// `AgentEnvelope._cap_payload`: the payload's length in characters is capped.
pub fn cap_envelope_payload(payload: &str) -> Result<(), String> {
    if payload.chars().count() > MAX_ENVELOPE_PAYLOAD_CHARS {
        return Err(format!(
            "envelope payload exceeds {MAX_ENVELOPE_PAYLOAD_CHARS} chars"
        ));
    }
    Ok(())
}

impl ContractModel for AgentEnvelope {
    fn validate(&self) -> Result<(), String> {
        cap_envelope_payload(&self.payload)
    }
}

/// One LLM call's telemetry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LLMCallRecord {
    #[serde(default = "new_uuid")]
    pub call_id: String,
    pub model: String,
    #[serde(default, deserialize_with = "lax::int")]
    pub input_tokens: i64,
    #[serde(default, deserialize_with = "lax::int")]
    pub output_tokens: i64,
    #[serde(default, deserialize_with = "lax::int")]
    pub duration_ms: i64,
    #[serde(default)]
    pub stop_reason: Option<StopReason>,
    #[serde(default)]
    pub error: Option<String>,
}

impl ContractModel for LLMCallRecord {}

/// One tool call's telemetry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub tool_call_id: String,
    pub name: String,
    pub arguments_json: String,
    #[serde(deserialize_with = "lax::boolean")]
    pub success: bool,
    #[serde(default, deserialize_with = "lax::int")]
    pub duration_ms: i64,
    #[serde(default)]
    pub error: Option<String>,
}

/// `ToolCallRecord._cap_arguments`: the arguments' UTF-8 size is capped.
pub fn cap_record_arguments(arguments_json: &str) -> Result<(), String> {
    if arguments_json.len() > MAX_TOOL_CALL_ARGUMENT_BYTES {
        return Err(format!(
            "tool-call record arguments exceed {MAX_TOOL_CALL_ARGUMENT_BYTES} bytes"
        ));
    }
    Ok(())
}

impl ContractModel for ToolCallRecord {
    fn validate(&self) -> Result<(), String> {
        cap_record_arguments(&self.arguments_json)
    }
}

/// Per-run summary with structural caps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    /// The run's attempt ledger, when the finalization gate kept one.
    #[serde(default)]
    pub attempt_ledger: Option<AttemptLedger>,
}

impl ContractModel for ExecutionReport {
    fn validate(&self) -> Result<(), String> {
        self.events.iter().try_for_each(ContractModel::validate)?;
        self.tool_calls
            .iter()
            .try_for_each(ContractModel::validate)?;
        self.subagent_runs
            .iter()
            .try_for_each(ContractModel::validate)?;
        if let Some(ledger) = &self.attempt_ledger {
            ledger.validate()?;
        }
        let caps: [(&str, usize, usize); 6] = [
            ("events", self.events.len(), MAX_REPORT_EVENTS),
            ("tool_calls", self.tool_calls.len(), MAX_TOOL_CALL_DETAILS),
            ("llm_calls", self.llm_calls.len(), MAX_LLM_CALL_DETAILS),
            ("warnings", self.warnings.len(), MAX_WARNINGS),
            ("subagent_runs", self.subagent_runs.len(), MAX_SUBAGENT_RUNS),
            ("artifacts", self.artifacts.len(), MAX_ARTIFACTS),
        ];
        for (name, len, cap) in caps {
            if len > cap {
                return Err(format!("{name} exceed {cap}"));
            }
        }
        Ok(())
    }
}

/// Pointer to a compacted tool-result blob.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CompactionSourceRef {
    pub blob_ref: String,
    #[serde(deserialize_with = "lax::int")]
    pub original_tokens: i64,
    pub sha256: String,
    #[serde(default = "default_compaction_label")]
    pub label: String,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub preview: String,
}

impl ContractModel for CompactionSourceRef {}

/// The JSON Schema of a tool's parameter list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolParameterSchema {
    #[serde(
        rename = "type",
        default = "object_type",
        deserialize_with = "object_literal"
    )]
    pub schema_type: String,
    #[serde(default)]
    pub properties: Map<String, Value>,
    #[serde(default)]
    pub required: Vec<String>,
    /// JSON Schema `additionalProperties`; `None` keeps the schema permissive.
    #[serde(default, deserialize_with = "lax::opt_boolean")]
    pub additional_properties: Option<bool>,
    /// Opts a tool into the chunked content-mutation recovery.
    #[serde(default, deserialize_with = "lax::opt_boolean")]
    pub chunkable_content_mutation: Option<bool>,
}

fn object_type() -> String {
    TOOL_PARAMETER_SCHEMA_TYPE.to_owned()
}

fn object_literal<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    use serde::de::Error as _;
    let value = String::deserialize(deserializer)?;
    if value == TOOL_PARAMETER_SCHEMA_TYPE {
        Ok(value)
    } else {
        Err(D::Error::custom(format!(
            "type: Input should be '{TOOL_PARAMETER_SCHEMA_TYPE}'"
        )))
    }
}

impl Default for ToolParameterSchema {
    fn default() -> Self {
        Self {
            schema_type: object_type(),
            properties: Map::new(),
            required: Vec::new(),
            additional_properties: None,
            chunkable_content_mutation: None,
        }
    }
}

impl ContractModel for ToolParameterSchema {}

/// The public surface of a registered tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: ToolParameterSchema,
    /// Prerequisite tool-call patterns that must be satisfied before this tool runs.
    #[serde(default)]
    pub preconditions: Option<Vec<String>>,
    /// Path-like argument names that satisfy `tool:{path}` preconditions.
    #[serde(default)]
    pub path_fields: Option<Vec<String>>,
}

impl ToolDefinition {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: ToolParameterSchema,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            preconditions: None,
            path_fields: None,
        }
    }
}

impl ContractModel for ToolDefinition {}

/// The payload submitted to a subagent dispatch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentTask {
    pub subagent_id: String,
    pub parent_run_id: String,
    pub task_prompt: String,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub background: bool,
    #[serde(default, deserialize_with = "lax::boolean")]
    pub notify_on_finish: bool,
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub expected_seconds: Option<f64>,
    #[serde(default, deserialize_with = "lax::opt_float")]
    pub timeout_seconds: Option<f64>,
}

/// `SubagentTask._cap_task`: the task's length in characters is capped.
pub fn cap_delegate_task(task_prompt: &str) -> Result<(), String> {
    if task_prompt.chars().count() > MAX_DELEGATE_TASK_CHARS {
        return Err(format!(
            "task_prompt exceeds {MAX_DELEGATE_TASK_CHARS} chars"
        ));
    }
    Ok(())
}

impl ContractModel for SubagentTask {
    fn validate(&self) -> Result<(), String> {
        cap_delegate_task(&self.task_prompt)
    }
}

#[cfg(test)]
mod evidence_order_tests {
    use super::*;

    fn read(json: serde_json::Value) -> Result<(), String> {
        let result: ToolResult = serde_json::from_value(json).map_err(|e| e.to_string())?;
        result.validate()
    }

    #[test]
    fn an_error_result_with_evidence_is_refused_as_an_error_result_first() {
        let err = read(serde_json::json!({
            "tool_call_id": "c", "content": "failed", "is_error": true,
            "evidence_records": [{"anything": 1}],
        }))
        .unwrap_err();
        assert_eq!(err, "an error ToolResult must not contain evidence records");
    }

    #[test]
    fn evidence_json_cannot_carry_is_refused_on_a_successful_result() {
        let err = read(serde_json::json!({
            "tool_call_id": "c", "content": "ok", "evidence_records": [{"anything": 1}],
        }))
        .unwrap_err();
        assert_eq!(
            err,
            "ToolResult evidence_records must contain EvidenceRecord values"
        );
        assert!(read(serde_json::json!({"tool_call_id": "c", "content": "ok"})).is_ok());
    }
}
