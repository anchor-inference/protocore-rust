// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Replays the golden cases of the core's data contracts, recorded from the
//! pinned package by `export/gate/golden_cases/contracts_core.py`: every
//! model case must be accepted or refused as the reference did and, when
//! accepted, dump to the same JSON; every call case must give the same result.

use std::str::FromStr;

use indexmap::IndexMap;
use protocore::contracts::attempt_ledger::{
    AttemptLedger, AttemptRecord, DeliverableDeclaration, VerificationRecord,
};
use protocore::contracts::events::{
    BY_REFERENCE_EVENTS, LIVE_ONLY_EVENT_NAMES, event_durability, payload_by_reference,
};
use protocore::contracts::evidence::{
    ArtifactDeclaration, CandidateBundle, CandidateReleasedProjection, CitationSpan,
    EvidenceLedger, EvidenceLedgerReference, EvidenceProducerBinding, EvidenceRecord,
    InheritedEvidencePrefix, RequirementsManifest, RunTreeOrigin, ToolEvidenceContext,
    VerificationCheckResult, VerificationFinding, VerificationLifecycle, VerificationReport,
    VerificationResourceUse, VerificationState, assert_verification_transition,
};
use protocore::contracts::hooks::{HookInvocation, HookResult, HookSpec};
use protocore::contracts::interrupt::{
    InterruptResolution, deserialise_interrupts, plan_resolution, serialise_interrupts,
};
use protocore::contracts::llm::{
    LLMObservabilityContext, LLMRequest, LLMResponse, LLMResponseUsage, LLMStreamEvent,
    ProviderDelta, ProviderFailure, VisionSupport, lift_verdict,
};
use protocore::contracts::middleware::{
    LifecycleContext, LifecycleDecision, LifecycleFailure, LifecycleOutcome, LifecycleScope,
};
use protocore::contracts::observability::{
    ManifestScope, ManifestValue, RequestManifest, build_request_manifest,
    read_manifest_schema_version,
};
use protocore::contracts::outcome::{RunCause, RunOutcome};
use protocore::contracts::recovery::{RecoveryBounds, RecoveryBudget, recoverable_after};
use protocore::contracts::resilience::{ResilienceDecision, RetryBudgetState, TransportCallSpec};
use protocore::contracts::step_settings::{StepSettings, settle_step_settings};
use protocore::contracts::tool_outcome::ToolInvocationRecord;
use protocore::contracts::tool_registry::{
    ToolGroup, ToolVisibilityPolicy, group_rules_text, make_tool_group, policy_admits,
    tool_group_of,
};
use protocore::contracts::tool_retrieval::reciprocal_rank_fusion;
use protocore::contracts::types::{
    AgentEnvelope, BlobMetadata, CompactionSourceRef, ContractModel, Event, ExecutionReport,
    ImageRefBlock, LLMCallRecord, Message, Run, RunState, Session, SkillManifest, SubagentDef,
    SubagentResult, SubagentTask, TextBlock, ThinkingBlock, Timestamp, Todo, ToolCall,
    ToolCallRecord, ToolDefinition, ToolParameterSchema, ToolPrecondition, ToolResult,
    ToolResultBlock, ToolResultImage, ToolUseBlock, lax, synthetic_recovery_origin,
};
use serde_json::{Map, Value, json};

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
        "int" => lax::int_from_value(input)
            .map(Value::from)
            .map_err(String::from),
        "float" => lax::float_from_value(input)
            .map(number_or_null)
            .map_err(String::from),
        "bool" => lax::bool_from_value(input)
            .map(Value::Bool)
            .map_err(String::from),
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
        "ProviderFailure" => dump::<ProviderFailure>(input),
        "LLMObservabilityContext" => dump::<LLMObservabilityContext>(input),
        "LLMRequest" => dump::<LLMRequest>(input),
        "LLMResponseUsage" => dump::<LLMResponseUsage>(input),
        "LLMStreamEvent" => dump::<LLMStreamEvent>(input),
        "ProviderDelta" => dump::<ProviderDelta>(input),
        "LLMResponse" => dump::<LLMResponse>(input),
        "VisionSupport" => dump::<VisionSupport>(input),
        "HookResult" => dump::<HookResult>(input),
        "HookSpec" => dump::<HookSpec>(input),
        "HookInvocation" => dump::<HookInvocation>(input),
        "LifecycleScope" => dump::<LifecycleScope>(input),
        "LifecycleContext" => dump::<LifecycleContext>(input),
        "LifecycleDecision" => dump::<LifecycleDecision>(input),
        "LifecycleFailure" => dump::<LifecycleFailure>(input),
        "LifecycleOutcome" => dump::<LifecycleOutcome>(input),
        "RunCause" => dump::<RunCause>(input),
        "ResilienceDecision" => dump::<ResilienceDecision>(input),
        "RetryBudgetState" => dump::<RetryBudgetState>(input),
        "TransportCallSpec" => dump::<TransportCallSpec>(input),
        "ToolInvocationRecord" => dump::<ToolInvocationRecord>(input),
        "StepSettings" => dump::<StepSettings>(input),
        "ManifestValue" => dump::<ManifestValue>(input),
        "RequestManifest" => dump::<RequestManifest>(input),
        "ToolVisibilityPolicy" => dump::<ToolVisibilityPolicy>(input),
        "ToolGroup" => dump::<ToolGroup>(input),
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
        _ => run_more_calls(call, input),
    }
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn opt_str(value: &Value) -> Option<&str> {
    value.as_str()
}

fn run_more_calls(call: &str, input: &Value) -> Result<Value, String> {
    match call {
        "recoverable_after" => {
            let outcome: RunOutcome = input["outcome"].as_str().unwrap_or("").parse()?;
            let cause = if input["cause"].is_null() {
                None
            } else {
                Some(RunCause::from_json(input["cause"].clone())?)
            };
            let budget = RecoveryBudget::from_dict(&input["budget"]).ok_or("budget")?;
            let raw = &input["bounds"];
            let bounds = RecoveryBounds {
                budget_max_attempts: raw["budget_max_attempts"].as_i64(),
                budget_max_seconds: raw["budget_max_seconds"].as_f64(),
                overflow_redrive_max_attempts: raw["overflow_redrive_max_attempts"]
                    .as_i64()
                    .unwrap_or(0),
                redrive_backoff_base_seconds: raw["redrive_backoff_base_seconds"]
                    .as_f64()
                    .unwrap_or(0.0),
                redrive_backoff_max_seconds: raw["redrive_backoff_max_seconds"]
                    .as_f64()
                    .unwrap_or(0.0),
            };
            let result = recoverable_after(
                outcome,
                cause.as_ref(),
                &budget,
                &bounds,
                input["now"].as_f64(),
            );
            Ok(result.map_or(Value::Null, |seconds| json!(seconds)))
        }
        "RecoveryBudget.from_dict" => Ok(RecoveryBudget::from_dict(input)
            .map_or(Value::Null, |budget| Value::Object(budget.to_dict()))),
        "deserialise_interrupts" => deserialise_interrupts(input)
            .map(|items| Value::Array(serialise_interrupts(&items)))
            .map_err(|error| error.to_string()),
        "plan_resolution" => {
            let pending =
                deserialise_interrupts(&input["pending"]).map_err(|error| error.to_string())?;
            let mut resolutions = IndexMap::new();
            for (key, value) in object(&input["resolutions"]) {
                let resolution = InterruptResolution::from_dict(&object(&value))
                    .map_err(|error| error.to_string())?;
                resolutions.insert(key, resolution);
            }
            let planned = plan_resolution(
                &pending,
                &resolutions,
                input["allow_partial"].as_bool().unwrap_or(false),
                input["now_ms"].as_i64(),
            )
            .map_err(|error| error.to_string())?;
            Ok(Value::Array(
                planned
                    .into_iter()
                    .map(|(item, resolution)| {
                        json!([item.interrupt_id, Value::Object(resolution.to_dict())])
                    })
                    .collect(),
            ))
        }
        "settle_step_settings" => {
            let previous = if input["previous"].is_null() {
                None
            } else {
                Some(StepSettings::from_json(input["previous"].clone())?)
            };
            settle_step_settings(&object(&input["values"]), previous.as_ref())
                .map(|settled| settled.to_json())
        }
        "build_request_manifest" => {
            let request = LLMRequest::from_json(input["request"].clone())?;
            let scope = ManifestScope {
                attempt_scope: "run/1".into(),
                constants_sha256: "c".repeat(64),
                inline_value_max_bytes: input["inline_value_max_bytes"].as_i64().unwrap_or(0),
                provider_chain_position: 1,
                provider_chain_model: Some("pm".into()),
            };
            let (manifest, bodies) = build_request_manifest(&request, &scope)?;
            let bodies: Map<String, Value> = bodies
                .into_iter()
                .map(|(key, body)| {
                    (
                        key,
                        Value::String(String::from_utf8(body).unwrap_or_default()),
                    )
                })
                .collect();
            Ok(
                json!({"manifest": manifest.to_json(), "manifest_id": manifest.manifest_id(), "bodies": bodies}),
            )
        }
        "read_manifest_schema_version" => read_manifest_schema_version(input)
            .map(Value::from)
            .map_err(|error| error.to_string()),
        "payload_by_reference" => {
            let name = input["name"].as_str().unwrap_or("");
            Ok(
                payload_by_reference(name, &object(&input["payload"]), BY_REFERENCE_EVENTS).map_or(
                    Value::Null,
                    |reference| {
                        json!({
                            "payload": reference.payload,
                            "field": reference.field,
                            "digest": reference.digest,
                            "value": reference.value,
                            "complete": reference.complete,
                        })
                    },
                ),
            )
        }
        "event_durability" => Ok(Value::String(
            event_durability(input.as_str().unwrap_or(""), LIVE_ONLY_EVENT_NAMES)
                .as_str()
                .into(),
        )),
        "reciprocal_rank_fusion" => {
            let rankings: Vec<Vec<String>> =
                serde_json::from_value(input["rankings"].clone()).map_err(|e| e.to_string())?;
            Ok(json!(reciprocal_rank_fusion(
                &rankings,
                input["limit"].as_i64().unwrap_or(0),
                input["rank_constant"].as_i64().unwrap_or(0)
            )))
        }
        "make_tool_group" => make_tool_group(
            input["name"].as_str().unwrap_or(""),
            input["description"].as_str().unwrap_or(""),
            input["dynamic"].as_bool().unwrap_or(false),
            opt_str(&input["prefix"]),
            input["load"].as_str().unwrap_or("auto"),
            input["instructions"].as_str().unwrap_or(""),
        )
        .map(|group| group.to_json()),
        "policy_admits" => {
            let policy = if input["policy"].is_null() {
                None
            } else {
                Some(ToolVisibilityPolicy::from_json(input["policy"].clone())?)
            };
            Ok(Value::Bool(policy_admits(
                policy.as_ref(),
                input["name"].as_str().unwrap_or(""),
            )))
        }
        "tool_group_of" => {
            let groups: Vec<ToolGroup> = input["groups"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|item| ToolGroup::from_json(item.clone()))
                        .collect::<Result<_, _>>()
                })
                .transpose()?
                .unwrap_or_default();
            Ok(Value::String(tool_group_of(
                input["name"].as_str().unwrap_or(""),
                opt_str(&input["explicit"]),
                &groups,
            )))
        }
        "group_rules_text" => Ok(Value::String(group_rules_text(
            input[0].as_str().unwrap_or(""),
            input[1].as_str().unwrap_or(""),
            input[2].as_str().unwrap_or(""),
        ))),
        "routing_key" => {
            let context = LLMObservabilityContext::from_json(input.clone())?;
            Ok(context
                .routing_key()
                .map_or(Value::Null, |key| Value::String(key.to_owned())))
        }
        "lift_verdict" => Ok(lift_verdict(
            input["retryable"].as_bool().unwrap_or(false),
            &object(&input["verdict"]),
        )
        .map_or(Value::Null, |failure| failure.to_json())),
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
            match (run_call(call, input), case.get("error")) {
                (Ok(result), None) if matches(&case["result"], &result) => {}
                (Ok(result), None) => failures.push(format!("{label}\n    got {result}")),
                (Err(error), None) => failures.push(format!("{label}\n    error {error}")),
                (Ok(result), Some(_)) => failures.push(format!("{label}\n    accepted: {result}")),
                (Err(error), Some(expected)) if expected.as_str() != Some(error.as_str()) => {
                    failures.push(format!("{label}\n    refused with {error:?}"));
                }
                (Err(_), Some(_)) => {}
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
