// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Replays the golden cases of the core's data contracts, recorded from the
//! pinned package by `export/gate/golden_cases/contracts_core.py`: every
//! model case must be accepted or refused as the reference did and, when
//! accepted, dump to the same JSON; every call case must give the same result.

use std::str::FromStr;

use protocore::contracts::attempt_ledger::{
    AttemptLedger, AttemptRecord, DeliverableDeclaration, VerificationRecord,
};
use protocore::contracts::evidence::{
    ArtifactDeclaration, CandidateBundle, CandidateReleasedProjection, CitationSpan,
    EvidenceLedger, EvidenceLedgerReference, EvidenceProducerBinding, EvidenceRecord,
    InheritedEvidencePrefix, RequirementsManifest, RunTreeOrigin, ToolEvidenceContext,
    VerificationCheckResult, VerificationFinding, VerificationLifecycle, VerificationReport,
    VerificationResourceUse, VerificationState, assert_verification_transition,
};
use protocore::contracts::types::{
    AgentEnvelope, BlobMetadata, CompactionSourceRef, ContractModel, Event, ExecutionReport,
    ImageRefBlock, LLMCallRecord, Message, Run, RunState, Session, SkillManifest, SubagentDef,
    SubagentResult, SubagentTask, TextBlock, ThinkingBlock, Timestamp, Todo, ToolCall,
    ToolCallRecord, ToolDefinition, ToolParameterSchema, ToolPrecondition, ToolResult,
    ToolResultBlock, ToolResultImage, ToolUseBlock, lax, synthetic_recovery_origin,
};
use serde_json::Value;

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/contracts_core.jsonl"
));

fn dump<T: ContractModel>(input: &Value) -> Result<Value, String> {
    T::from_json(input.clone()).map(|model| model.to_json())
}

fn number_or_null(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

fn run_model(model: &str, input: &Value) -> Result<Value, String> {
    match model {
        "datetime" => Timestamp::from_json(input)
            .map(|stamp| Value::String(stamp.to_iso()))
            .map_err(|error| error.to_string()),
        "int" => lax::int_from_value(input).map(Value::from),
        "float" => lax::float_from_value(input).map(number_or_null),
        "bool" => lax::bool_from_value(input).map(Value::Bool),
        "TextBlock" => dump::<TextBlock>(input),
        "ThinkingBlock" => dump::<ThinkingBlock>(input),
        "ImageRefBlock" => dump::<ImageRefBlock>(input),
        "ToolResultImage" => dump::<ToolResultImage>(input),
        "ToolUseBlock" => dump::<ToolUseBlock>(input),
        "ToolResultBlock" => dump::<ToolResultBlock>(input),
        "Message" => dump::<Message>(input),
        "ToolCall" => dump::<ToolCall>(input),
        "ToolResult" => dump::<ToolResult>(input),
        "ToolPrecondition" => dump::<ToolPrecondition>(input),
        "Event" => dump::<Event>(input),
        "Run" => dump::<Run>(input),
        "RunState" => dump::<RunState>(input),
        "Session" => dump::<Session>(input),
        "Todo" => dump::<Todo>(input),
        "SkillManifest" => dump::<SkillManifest>(input),
        "SubagentDef" => dump::<SubagentDef>(input),
        "SubagentResult" => dump::<SubagentResult>(input),
        "BlobMetadata" => dump::<BlobMetadata>(input),
        "AgentEnvelope" => dump::<AgentEnvelope>(input),
        "LLMCallRecord" => dump::<LLMCallRecord>(input),
        "ToolCallRecord" => dump::<ToolCallRecord>(input),
        "ExecutionReport" => dump::<ExecutionReport>(input),
        "CompactionSourceRef" => dump::<CompactionSourceRef>(input),
        "ToolParameterSchema" => dump::<ToolParameterSchema>(input),
        "ToolDefinition" => dump::<ToolDefinition>(input),
        "SubagentTask" => dump::<SubagentTask>(input),
        "DeliverableDeclaration" => dump::<DeliverableDeclaration>(input),
        "VerificationRecord" => dump::<VerificationRecord>(input),
        "AttemptRecord" => dump::<AttemptRecord>(input),
        "AttemptLedger" => dump::<AttemptLedger>(input),
        "RequirementsManifest" => dump::<RequirementsManifest>(input),
        "ArtifactDeclaration" => dump::<ArtifactDeclaration>(input),
        "CitationSpan" => dump::<CitationSpan>(input),
        "RunTreeOrigin" => dump::<RunTreeOrigin>(input),
        "EvidenceRecord" => dump::<EvidenceRecord>(input),
        "EvidenceProducerBinding" => dump::<EvidenceProducerBinding>(input),
        "ToolEvidenceContext" => dump::<ToolEvidenceContext>(input),
        "InheritedEvidencePrefix" => dump::<InheritedEvidencePrefix>(input),
        "EvidenceLedger" => dump::<EvidenceLedger>(input),
        "EvidenceLedgerReference" => dump::<EvidenceLedgerReference>(input),
        "CandidateBundle" => dump::<CandidateBundle>(input),
        "VerificationFinding" => dump::<VerificationFinding>(input),
        "VerificationResourceUse" => dump::<VerificationResourceUse>(input),
        "VerificationCheckResult" => dump::<VerificationCheckResult>(input),
        "VerificationReport" => dump::<VerificationReport>(input),
        "CandidateReleasedProjection" => dump::<CandidateReleasedProjection>(input),
        "VerificationLifecycle" => dump::<VerificationLifecycle>(input),
        other => Err(format!("no Rust model for {other}")),
    }
}

fn run_call(call: &str, input: &Value) -> Result<Value, String> {
    match call {
        "EvidenceLedger.digest" => {
            EvidenceLedger::from_json(input.clone()).map(|ledger| Value::String(ledger.digest()))
        }
        "synthetic_recovery_origin" => {
            let kind = if input.is_null() { None } else { Some(input) };
            Ok(Value::String(
                synthetic_recovery_origin(kind).as_str().to_owned(),
            ))
        }
        "assert_verification_transition" => {
            let source = VerificationState::from_str(input[0].as_str().unwrap_or(""))?;
            let target = VerificationState::from_str(input[1].as_str().unwrap_or(""))?;
            Ok(Value::Bool(
                assert_verification_transition(source, target).is_ok(),
            ))
        }
        "AttemptLedger.compute_outcome" => AttemptLedger::from_json(input.clone()).map(|ledger| {
            serde_json::json!([ledger.compute_outcome(), ledger.unresolved_required_count()])
        }),
        other => Err(format!("no Rust call for {other}")),
    }
}

/// Whether `actual` matches `expected`, where `"<uuid>"` / `"<datetime>"` in
/// `expected` stand for a value a default factory made.
fn matches(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::String(marker), Value::String(text)) if marker == "<uuid>" => {
            uuid::Uuid::parse_str(text).is_ok()
        }
        (Value::String(marker), Value::String(text)) if marker == "<datetime>" => {
            Timestamp::parse_str(text).is_ok_and(|stamp| stamp.is_aware())
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().zip(right.iter()).all(
                    |((left_key, left_value), (right_key, right_value))| {
                        left_key == right_key && matches(left_value, right_value)
                    },
                )
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| matches(left, right))
        }
        (Value::Number(left), Value::Number(right)) => match (left.as_i64(), right.as_i64()) {
            (Some(left), Some(right)) => left == right,
            _ => left.as_f64() == right.as_f64() && left.is_f64() == right.is_f64(),
        },
        _ => expected == actual,
    }
}

#[test]
fn golden_contracts_core() {
    let mut failures = Vec::new();
    let mut total = 0;
    for (number, line) in GOLDEN.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        total += 1;
        let case: Value = serde_json::from_str(line).expect("a golden line is JSON");
        let input = &case["input"];
        let label = format!(
            "line {}: {}",
            number + 1,
            line.chars().take(160).collect::<String>()
        );
        if case["kind"] == "call" {
            let call = case["call"].as_str().unwrap_or_default();
            match run_call(call, input) {
                Ok(result) if matches(&case["result"], &result) => {}
                Ok(result) => failures.push(format!("{label}\n    got {result}")),
                Err(error) => failures.push(format!("{label}\n    error {error}")),
            }
            continue;
        }
        let model = case["model"].as_str().unwrap_or_default();
        let outcome = run_model(model, input);
        match (case["ok"].as_bool().unwrap_or(false), outcome) {
            (true, Ok(actual)) if matches(&case["dump"], &actual) => {}
            (true, Ok(actual)) => failures.push(format!("{label}\n    got {actual}")),
            (true, Err(error)) => failures.push(format!("{label}\n    refused: {error}")),
            (false, Ok(actual)) => failures.push(format!("{label}\n    accepted: {actual}")),
            // A date-time refusal also states Pydantic's error type and text.
            (false, Err(error))
                if model == "datetime" && case["msg"].as_str() != Some(error.as_str()) =>
            {
                failures.push(format!("{label}\n    refused with {error:?}"));
            }
            (false, Err(_)) => {}
        }
    }
    assert!(total > 0, "no golden cases");
    assert!(
        failures.is_empty(),
        "{} of {total} golden cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
