// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ ea08fcd:
//! `resume_from_snapshot` (`:3622-4263`) and
//! `_restore_provider_chain_position` (`:3543-3620`).
//!
//! Refusals come first: the delivery binding, the run identity, the deadline
//! clock, the tree ledger, every value that can fail to parse, and the
//! provider chain - in the reference's order - so a refused snapshot leaves
//! the engine as it was. The chain is re-seated before `self.history = …`
//! (`:3773-3776`); its refusal changes nothing.
//!
//! The snapshot has already been brought to the current schema by the
//! caller (`migrate_snapshot`, the snapshot area's). A field the native
//! engine does not hold is restored only when it carries the value a fresh
//! engine writes for it (`UNHELD_FIELDS`); any other value is a loud
//! [`TurnError::Unbuilt`] naming the field, raised before the first change,
//! instead of a run that quietly forgot it.

use std::collections::HashSet;

use serde_json::{Map, Value};

use super::state::PromptAnchor;
use super::{QueryEngine, TurnError};
use crate::contracts::interrupt::deserialise_interrupts;
use crate::contracts::outcome::RunCause;
use crate::contracts::snapshot::RUN_SCOPED_STATE_SNAPSHOT_KEY;
use crate::contracts::step_settings::StepSettings;
use crate::contracts::types::{ContractModel, Message};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::history::HistorySnapshot;
use crate::runtime::compact_checkpoint::CompactCheckpoint;
use crate::runtime::context::compaction::CompactionState;
use crate::runtime::context::manager::RestoreRow;
use crate::runtime::deadline_clock::{DeadlineValue, restore_deadline_clock};
use crate::runtime::live_control::QueueEntry;
use crate::runtime::longfile_convergence::LongfileState;
use crate::runtime::loop_state::{LoopState, assert_awaiting_is_witnessed};
use crate::runtime::pending_reads::PendingReadsState;
use crate::runtime::run_work_budget::RcAllowances;
use crate::runtime::usage::TokenUsage;

const AREA: &str = "resume";

/// The run continuity a snapshot must state outright
/// (`_REQUIRED_CONTINUITY_FIELDS`, `query_engine.py:195-207`).
pub const REQUIRED_CONTINUITY_FIELDS: &[&str] = &[
    "compact_checkpoint",
    "active_rule_paths",
    "discovered_rules",
    "session_grants",
    "profile_audit",
    "spans",
    "discovered_tools",
    "deferred_tool_groups",
    "tool_group_rules_given",
    "tool_group_rules_mark",
    "skill_catalog_block_sha256",
];

/// The keys of the payload a resume reads into the engine's state, besides
/// the identity, the continuity block and [`unheld_fields`].
pub const RESTORED_FIELDS: &[&str] = &[
    "schema_version",
    "verification_delivery",
    "model_name",
    "provider_chain_advances",
    "provider_chain_model_name",
    "run_started_epoch",
    "run_deadline_elapsed_seconds",
    "run_scoped_state",
    "history",
    "state",
    "turn_count",
    "pending_interrupts",
    "background_task_ids",
    "usage",
    "last_observed_prompt_tokens",
    "prompt_anchor",
    "request_overhead_tokens_raw",
    "token_estimate_calibration",
    "token_estimate_calibration_model",
    "compaction",
    "last_heartbeat_ms",
    "terminal_only_active",
    "terminal_call_forced",
    "terminal_call_forced_attempts",
    "terminal_call_forced_mode",
    "stop_requested",
    "turns_since_last_byte_adding_mutation",
    "steer_queue",
    "follow_up_queue",
    "live_model_name",
    "reasoning_length_cut_count",
    "reasoning_recovery_thinking_enabled",
    "reasoning_recovery_effort",
    "run_cause",
    "last_step_settings",
    "last_request_manifest",
    "run_delegated",
    "live_reasoning_effort",
    "live_thinking_enabled",
    "classified_reasoning_effort",
    "reasoning_effort_classified",
    "run_settled_emitted",
    "tool_call_ledger",
    "tool_call_ledger_seq",
    "tool_call_ledger_truncated",
    "message_calls_admitted",
    "circuit_breaker_trip_caps",
    "message_calls_carried",
    "circuit_broken_tools",
    "circuit_breaker_trip_caps",
    "refused_tool_call_ids",
    "circuit_breaker_notified_tools",
    "circuit_breaker_streak",
    "pre_terminal_self_verify_used",
    "self_verify_extra_turns_used",
    "pre_dispatch_terminal_verify_used",
    "terminal_candidate",
    "terminal_candidate_reveto_used",
    "finalize_prose_gate_used",
    "pointer_answer_repair_attempts",
    "pointer_answer_repair_released",
    "identical_tool_counts",
    "loop_guard_nudge_count",
    "soft_stop_cause",
    "soft_stop_stage",
    "longfile_voluntary_seal_used",
    "longfile_salvage_seq",
    "longfile_appends_per_path",
    "longfile_truncated_paths",
    "longfile_finalized",
    "longfile_last_mutation_truncated",
    "longfile_mutation_deltas",
    "longfile_active_file_lines",
    "longfile_active_file_bytes",
    "longfile_active_path",
    "longfile_forced_finalizes",
    "longfile_forced_appends",
    "pending_reads_forced_attempts",
    "pending_reads_abandoned",
    "pending_reads_satisfied",
    "pending_read_paths",
    "tool_precondition_index",
    "tool_precondition_calls",
    "tool_precondition_attempts",
    "tool_precondition_last_error",
    "open_intents",
    "usage_rows",
    "lanes",
    "pinned_tool_result_ids",
    "trimmed_tool_result_ids",
    "verification",
];

/// The keys of the payload no resume reads: derived from the rest, or
/// evidence for the host (`has_final_answer`, …).
pub const NOT_RESTORED_FIELDS: &[&str] = &["has_final_answer"];

/// The run identity a snapshot is bound to (`:3672-3690`).
pub const IDENTITY_FIELDS: &[&str] = &[
    "run_id",
    "tenant_id",
    "session_id",
    "root_run_id",
    "parent_run_id",
    "subagent_id",
];

/// Whether a resume reads `key` of a snapshot at all. A key that is not one
/// of the payload's is ignored, as the reference ignores it, without being
/// converted.
pub fn is_snapshot_field(key: &str) -> bool {
    RESTORED_FIELDS.contains(&key)
        || IDENTITY_FIELDS.contains(&key)
        || REQUIRED_CONTINUITY_FIELDS.contains(&key)
        || NOT_RESTORED_FIELDS.contains(&key)
        || unheld_fields().iter().any(|(field, _)| *field == key)
}

/// The largest magnitude of a number in a snapshot's counters: the
/// interoperable integer range of I-JSON (RFC 7493, section 2.2),
/// `±(2**53 - 1)`, which every JSON store and a double can hold exactly.
///
/// The reference counts in Python integers and never overflows; the native
/// engine counts in `i64`. A counter restored within this range can grow by
/// `2**63 - 2**53` (about 9.2e18) steps, and a sum of up to 1024 such
/// counters stays an `i64`, so no arithmetic on a restored counter can
/// overflow. A value past it is refused at the resume, before anything
/// changed, with the `ValueError` the reference raises for a counter it
/// cannot read, instead of a run that ends in a panic at its next step.
pub const SNAPSHOT_NUMBER_LIMIT: i64 = (1 << 53) - 1;

/// The top-level fields of a snapshot that hold the engine's counters and
/// nothing a host wrote: every number in them, at any depth, is held to
/// [`SNAPSHOT_NUMBER_LIMIT`]. The history, the queues, the intents and the
/// other fields that carry the host's own data are not walked.
pub const COUNTER_FIELDS: &[&str] = &[
    "turn_count",
    "usage",
    "last_observed_prompt_tokens",
    "prompt_anchor",
    "request_overhead_tokens_raw",
    "compaction",
    "last_heartbeat_ms",
    "terminal_call_forced_attempts",
    "self_verify_extra_turns_used",
    "pointer_answer_repair_attempts",
    "tool_precondition_index",
    "tool_precondition_calls",
    "tool_precondition_attempts",
    "pending_reads_forced_attempts",
    "turns_since_last_byte_adding_mutation",
    "longfile_forced_appends",
    "longfile_forced_finalizes",
    "longfile_active_file_bytes",
    "longfile_active_file_lines",
    "longfile_salvage_seq",
    "longfile_mutation_deltas",
    "longfile_appends_per_path",
    "message_calls_admitted",
    "circuit_breaker_trip_caps",
    "loop_guard_nudge_count",
    "reasoning_length_cut_count",
    "identical_tool_counts",
    "circuit_breaker_streak",
    "discovered_tools",
    "tool_call_ledger",
    "tool_call_ledger_seq",
    "provider_chain_advances",
    "run_scoped_state",
    "usage_rows",
    "lanes",
];

/// `SNAPSHOT_NUMBER_LIMIT` for one counter `int()` read.
fn bounded(value: i64, field: &str) -> Result<i64, ResumeError> {
    if value.unsigned_abs() > SNAPSHOT_NUMBER_LIMIT.unsigned_abs() {
        return Err(out_of_range(&value.to_string(), field));
    }
    Ok(value)
}

fn out_of_range(value: &str, field: &str) -> ResumeError {
    refused(format!(
        "snapshot {field} is {value}, outside the range a native engine restores a counter \
         from (-{SNAPSHOT_NUMBER_LIMIT}..{SNAPSHOT_NUMBER_LIMIT})"
    ))
}

/// Every number of the [`COUNTER_FIELDS`] within [`SNAPSHOT_NUMBER_LIMIT`];
/// the first one past it is refused, naming its field.
pub fn check_counter_numbers(snapshot: &Map<String, Value>) -> Result<(), ResumeError> {
    let limit = SNAPSHOT_NUMBER_LIMIT;
    for field in COUNTER_FIELDS {
        let Some(value) = snapshot.get(*field) else {
            continue;
        };
        // An explicit stack: the depth of the value is the snapshot's.
        let mut stack = vec![value];
        while let Some(value) = stack.pop() {
            match value {
                Value::Number(n) => {
                    let within = match (n.as_i64(), n.as_f64()) {
                        (Some(i), _) => i.unsigned_abs() <= limit.unsigned_abs(),
                        (None, Some(f)) if n.is_f64() => f.abs().trunc() <= limit as f64,
                        _ => false,
                    };
                    if !within {
                        return Err(out_of_range(&n.to_string(), field));
                    }
                }
                Value::Array(items) => stack.extend(items.iter()),
                Value::Object(map) => stack.extend(map.values()),
                _ => {}
            }
        }
    }
    Ok(())
}

/// The fields a resume restores into state the native engine does not
/// hold, with the value a fresh engine's snapshot writes for each
/// (`snapshot.rs`). A snapshot whose field differs is refused loudly.
pub fn unheld_fields() -> Vec<(&'static str, Value)> {
    Vec::new()
}

/// A value `<module>.<class>.model_validate` refused ([`ResumeError::Validation`]).
#[derive(Debug)]
pub struct ValidationRefusal {
    /// The module that declares the model.
    pub module: &'static str,
    /// The model's class name.
    pub class: &'static str,
    /// The value the model refused.
    pub value: Value,
    /// Why, as the crate read it.
    pub message: String,
}

/// Why a resume did not happen.
#[derive(Debug)]
pub enum ResumeError {
    /// `ValueError(message)`: the snapshot is refused, nothing changed.
    Refused(String),
    /// `InvalidDeadlineSnapshot(message)` (a `ValueError`): the persisted
    /// deadline clock is not a finite non-negative number; nothing changed.
    Deadline(String),
    /// `ManifestSchemaError(message)` (a `ValueError`): the reference to
    /// the last request manifest cannot be read; nothing changed.
    ManifestSchema(String),
    /// `UnwitnessedAwaitError(message)` (a `ValueError`): the snapshot is
    /// `AWAITING` with no pending interrupt. Raised as the reference raises
    /// it (`query_engine.py:3775-3791`), after the history, the state, the
    /// turn count and the (empty) interrupts were assigned.
    UnwitnessedAwait(String),
    /// `<module>.<class>.model_validate(value)` refused the value: the host
    /// raises the model's own `ValidationError` by validating it again.
    /// `message` is the crate's reading of the refusal.
    Validation(Box<ValidationRefusal>),
    /// A part the native engine cannot restore yet, or a port's error.
    Turn(TurnError),
}

impl From<TurnError> for ResumeError {
    fn from(error: TurnError) -> Self {
        Self::Turn(error)
    }
}

fn refused(message: impl Into<String>) -> ResumeError {
    ResumeError::Refused(message.into())
}

/// The `TypeError` the reference raises for a value of the wrong type
/// (`int(None)`, iterating a `bool`), before anything changed.
fn type_error(message: impl Into<std::sync::Arc<str>>) -> ResumeError {
    ResumeError::Turn(TurnError::Port(PortError::exception(
        ["builtins.TypeError", "builtins.Exception"],
        message,
    )))
}

/// The `AttributeError` of `.get(...)` on a value that is not a mapping.
fn attribute_error(message: impl Into<std::sync::Arc<str>>) -> ResumeError {
    ResumeError::Turn(TurnError::Port(PortError::exception(
        ["builtins.AttributeError", "builtins.Exception"],
        message,
    )))
}

/// `'<type>' object has no attribute 'get'`: what `value.get(...)` raises
/// on a value that is not a mapping.
fn no_get(value: &Value) -> ResumeError {
    attribute_error(format!(
        "'{}' object has no attribute 'get'",
        json_type(value)
    ))
}

/// What a resume changed on the engine's configuration, which the host
/// keeps a copy of (`self.config = replace(self.config, ...)`).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ResumeOutcome {
    /// The model the resumed run calls.
    pub model_name: String,
    /// The token estimate's calibration the snapshot carried.
    pub token_estimate_calibration: f64,
}

/// `int(value)` of a JSON value as Python reads it.
fn py_int(value: &Value, field: &str) -> Result<i64, ResumeError> {
    py_int_unbounded(value, field).and_then(|int| bounded(int, field))
}

fn py_int_unbounded(value: &Value, field: &str) -> Result<i64, ResumeError> {
    match value {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => n
            .as_i64()
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .filter(|f| f.abs().trunc() <= SNAPSHOT_NUMBER_LIMIT as f64)
                    .map(|f| f.trunc() as i64)
            })
            .ok_or_else(|| out_of_range(&n.to_string(), field)),
        Value::String(s) if is_decimal_literal(s.trim()) && s.trim().parse::<i64>().is_err() => {
            Err(out_of_range(s.trim(), field))
        }
        Value::String(s) => s.trim().parse::<i64>().map_err(|_| {
            refused(format!(
                "invalid literal for int() with base 10: {}",
                crate::contracts::config::python_str_repr(s)
            ))
        }),
        _ => Err(type_error(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            json_type(value)
        ))),
    }
}

/// A literal `int()` reads as a whole number, too long for an `i64`.
fn is_decimal_literal(text: &str) -> bool {
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `int(snapshot.get(key, default))`.
fn int_or(snapshot: &Map<String, Value>, key: &str, default: i64) -> Result<i64, ResumeError> {
    snapshot.get(key).map_or(Ok(default), |v| py_int(v, key))
}

/// `bool(snapshot.get(key, False))`.
fn truthy(snapshot: &Map<String, Value>, key: &str) -> bool {
    snapshot
        .get(key)
        .is_some_and(|v| !crate::runtime::live_control::py_falsy(v))
}

/// The efforts a snapshot carries (`:4125-4137`).
struct RestoredEfforts {
    live: Option<String>,
    classified: Option<String>,
    classified_flag: bool,
}

/// `live_effort if isinstance(live_effort, str) else None`, the classified
/// one only when it is one of the core's efforts, and the flag only when it
/// is `True` itself.
fn parse_efforts(snapshot: &Map<String, Value>) -> RestoredEfforts {
    let live = match snapshot.get("live_reasoning_effort") {
        Some(Value::String(effort)) => Some(effort.clone()),
        _ => None,
    };
    let classified = match snapshot.get("classified_reasoning_effort") {
        Some(Value::String(effort))
            if super::config::REASONING_EFFORTS.contains(&effort.as_str()) =>
        {
            Some(effort.clone())
        }
        _ => None,
    };
    RestoredEfforts {
        live,
        classified,
        classified_flag: snapshot.get("reasoning_effort_classified") == Some(&Value::Bool(true)),
    }
}

/// The tool-call ledger a snapshot carries.
struct RestoredLedger {
    entries: Vec<Map<String, Value>>,
    seq: i64,
}

/// `str(value)` of a JSON scalar as Python writes it; `None` for what the
/// native port does not spell (a float, a list, a dict).
fn py_str_of_scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(true) => Some("True".into()),
        Value::Bool(false) => Some("False".into()),
        Value::Null => Some("None".into()),
        Value::Number(n) => n.as_i64().map(|i| i.to_string()),
        _ => None,
    }
}

/// `snapshot.get("tool_call_ledger") or []`, each dict entry as
/// `{"seq": int(...), "name": str(...), "ok": bool(...)}`, and
/// `int(snapshot.get("tool_call_ledger_seq", len(ledger)))` (`:4152-4164`).
fn parse_tool_call_ledger(snapshot: &Map<String, Value>) -> Result<RestoredLedger, ResumeError> {
    let mut entries = Vec::new();
    {
        for item in iterated(snapshot.get("tool_call_ledger"), "tool_call_ledger")? {
            let Value::Object(entry) = item else {
                continue;
            };
            let seq = entry
                .get("seq")
                .map_or(Ok(0), |v| py_int(v, "tool_call_ledger seq"))?;
            let name = match entry.get("name") {
                None => String::new(),
                Some(value) => py_str_of_scalar(value).ok_or_else(|| {
                    ResumeError::Turn(TurnError::unbuilt(
                        AREA,
                        "resume_from_snapshot of a tool_call_ledger name that is not a string",
                    ))
                })?,
            };
            let ok = entry
                .get("ok")
                .is_some_and(|v| !crate::runtime::live_control::py_falsy(v));
            let mut restored = Map::new();
            restored.insert("seq".into(), Value::from(seq));
            restored.insert("name".into(), Value::from(name));
            restored.insert("ok".into(), Value::Bool(ok));
            entries.push(restored);
        }
    }
    let seq = match snapshot.get("tool_call_ledger_seq") {
        None => i64::try_from(entries.len()).unwrap_or(i64::MAX),
        Some(value) => py_int(value, "tool_call_ledger_seq")?,
    };
    Ok(RestoredLedger { entries, seq })
}

/// `_as_snapshot_count(value)`.
fn as_snapshot_count(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) => n.as_i64().map_or(0, |v| v.max(0)),
        _ => 0,
    }
}

/// `_parse_prompt_anchor(raw)`.
fn parse_prompt_anchor(raw: Option<&Value>) -> Option<(String, i64, i64)> {
    let raw = raw?.as_object()?;
    let model = raw.get("model")?.as_str()?;
    let prompt_tokens = raw.get("prompt_tokens")?.as_i64()?;
    let prefix_length = raw.get("prefix_length")?.as_i64()?;
    if prompt_tokens <= 0 || prefix_length < 0 {
        return None;
    }
    Some((model.to_string(), prompt_tokens, prefix_length))
}

/// The continuity the native engine holds, parsed before any change.
struct Continuity {
    compact_checkpoint: Option<CompactCheckpoint>,
    records: ContinuityRecords,
    deferred_tool_groups: Option<Vec<String>>,
    tool_group_rules_given: Vec<String>,
    tool_group_rules_mark: String,
    skill_catalog_block_sha256: Option<String>,
}

/// `_parse_run_continuity(snapshot)` for the fields the native engine holds;
/// the rest are [`unheld_fields`].
fn parse_continuity(snapshot: &Map<String, Value>) -> Result<Continuity, ResumeError> {
    for key in REQUIRED_CONTINUITY_FIELDS {
        if !snapshot.contains_key(*key) {
            return Err(refused(format!(
                "snapshot is missing the run continuity field '{key}'"
            )));
        }
    }
    let compact_checkpoint = match &snapshot["compact_checkpoint"] {
        Value::Object(raw) => {
            let mut checkpoint = CompactCheckpoint::from_dict(raw);
            checkpoint.retained_from_index = as_snapshot_count(raw.get("retained_from_index"));
            Some(checkpoint)
        }
        Value::Null => None,
        _ => {
            return Err(refused(
                "snapshot compact_checkpoint is neither a mapping nor absent",
            ));
        }
    };
    if !snapshot["discovered_rules"].is_array() {
        return Err(refused("snapshot discovered_rules is not a list"));
    }
    let strings = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| i.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    Ok(Continuity {
        compact_checkpoint,
        records: parse_continuity_records(snapshot)?,
        deferred_tool_groups: snapshot["deferred_tool_groups"]
            .is_array()
            .then(|| strings(&snapshot["deferred_tool_groups"])),
        tool_group_rules_given: iterated(
            Some(&snapshot["tool_group_rules_given"]),
            "tool_group_rules_given",
        )?
        .into_iter()
        .filter_map(|item| match item {
            Value::String(name) => Some(name),
            _ => None,
        })
        .collect(),
        tool_group_rules_mark: snapshot["tool_group_rules_mark"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        skill_catalog_block_sha256: snapshot["skill_catalog_block_sha256"]
            .as_str()
            .map(str::to_string),
    })
}

/// The run's records a snapshot carries (`_parse_run_continuity`,
/// `query_engine.py:350-385`, and the usage rows and lanes, `:4193-4220`).
struct ContinuityRecords {
    active_rule_paths: Vec<String>,
    discovered_rules: Vec<crate::runtime::rules_activation::RuleFile>,
    session_grants: Vec<crate::runtime::permission_widen::SessionGrant>,
    profile_audit: Vec<Map<String, Value>>,
    spans: Vec<crate::runtime::telemetry::Span>,
    usage_rows: Vec<crate::runtime::usage_ledger::UsageRow>,
    lanes: Vec<crate::runtime::lanes::Lane>,
}

/// What `for item in value or []` iterates: a list's items, a dict's keys,
/// a string's characters; anything else truthy is the `TypeError` of
/// iterating it, refused here.
fn iterated(value: Option<&Value>, field: &str) -> Result<Vec<Value>, ResumeError> {
    let _ = field;
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(Vec::new()),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => Ok(Vec::new()),
        Some(other) => py_iter(other),
    }
}

/// What `for item in value` iterates, with no `or []` in front: `None`, a
/// number and a `bool` are the `TypeError` of iterating them.
fn py_iter(value: &Value) -> Result<Vec<Value>, ResumeError> {
    match value {
        Value::Array(items) => Ok(items.clone()),
        Value::Object(map) => Ok(map.keys().cloned().map(Value::String).collect()),
        Value::String(text) => Ok(text.chars().map(|c| Value::String(c.into())).collect()),
        other => Err(type_error(format!(
            "'{}' object is not iterable",
            json_type(other)
        ))),
    }
}

/// `str(item.get(key, default))`.
fn str_field(item: &Map<String, Value>, key: &str, default: &str) -> String {
    item.get(key)
        .map_or_else(|| default.to_string(), crate::runtime::live_control::py_str)
}

/// `item.get(key)` where the record keeps an optional string: a value that
/// is neither is a record the native engine cannot hold, refused loudly.
fn optional_str(
    item: &Map<String, Value>,
    key: &str,
    field: &str,
) -> Result<Option<String>, ResumeError> {
    match item.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(ResumeError::Turn(TurnError::unbuilt(
            AREA,
            format!("resume_from_snapshot of a {field} row whose {key} is not a string"),
        ))),
    }
}

fn parse_continuity_records(
    snapshot: &Map<String, Value>,
) -> Result<ContinuityRecords, ResumeError> {
    use crate::runtime::live_control::py_falsy;
    let rows = |field: &str| -> Result<Vec<Map<String, Value>>, ResumeError> {
        Ok(iterated(snapshot.get(field), field)?
            .into_iter()
            .filter_map(|item| match item {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .collect())
    };
    let active_rule_paths = iterated(snapshot.get("active_rule_paths"), "active_rule_paths")?
        .into_iter()
        .filter_map(|item| match item {
            Value::String(path) => Some(path),
            _ => None,
        })
        .collect();
    // `raw_rules` is checked to be a list (above): its dict items.
    let discovered_rules = rows("discovered_rules")?
        .iter()
        .map(|item| crate::runtime::rules_activation::RuleFile {
            path: str_field(item, "path", ""),
            body: str_field(item, "body", ""),
            origin: str_field(item, "origin", "workspace"),
        })
        .collect();
    let mut session_grants = Vec::new();
    for item in iterated(snapshot.get("session_grants"), "session_grants")? {
        match item {
            Value::Object(raw) => {
                let kind = raw.get("kind").map(crate::runtime::live_control::py_str);
                let value = raw.get("value").map(crate::runtime::live_control::py_str);
                session_grants.push(
                    crate::runtime::permission_widen::CommandGrant::from_parts(
                        kind.as_deref(),
                        value.as_deref(),
                    )
                    .into(),
                );
            }
            // Anything that is not a row travels as itself.
            other => {
                session_grants.push(crate::runtime::permission_widen::SessionGrant::Value(other));
            }
        }
    }
    let profile_audit = rows("profile_audit")?;
    let mut spans = Vec::new();
    for item in rows("spans")? {
        let attributes = match item.get("attributes") {
            None => Map::new(),
            Some(value) if py_falsy(value) => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(other) => {
                return Err(ResumeError::Turn(TurnError::unbuilt(
                    AREA,
                    format!(
                        "resume_from_snapshot of a span whose attributes are a {}",
                        json_type(other)
                    ),
                )));
            }
        };
        spans.push(crate::runtime::telemetry::Span {
            name: str_field(&item, "name", ""),
            attributes,
        });
    }
    let mut usage_rows = Vec::new();
    for item in rows("usage_rows")? {
        let int = |key: &str| -> Result<i64, ResumeError> {
            item.get(key)
                .map_or(Ok(0), |value| py_int(value, &format!("usage_rows {key}")))
        };
        usage_rows.push(crate::runtime::usage_ledger::UsageRow {
            seq: int("seq")?,
            kind: str_field(&item, "kind", "inference"),
            run_id: str_field(&item, "run_id", ""),
            operation_id: optional_str(&item, "operation_id", "usage")?,
            input_tokens: int("input_tokens")?,
            output_tokens: int("output_tokens")?,
            success: item.get("success").is_none_or(|v| !py_falsy(v)),
        });
    }
    let mut lanes = Vec::new();
    for item in rows("lanes")? {
        let mut toolset = Vec::new();
        for name in iterated(item.get("toolset"), "lanes toolset")? {
            match name {
                Value::String(name) => toolset.push(name),
                other => {
                    return Err(ResumeError::Turn(TurnError::unbuilt(
                        AREA,
                        format!(
                            "resume_from_snapshot of a lane whose toolset holds a {}",
                            json_type(&other)
                        ),
                    )));
                }
            }
        }
        lanes.push(crate::runtime::lanes::Lane {
            lane_id: str_field(&item, "lane_id", "main"),
            cursor: item
                .get("cursor")
                .map_or(Ok(0), |value| py_int(value, "lanes cursor"))?,
            model: str_field(&item, "model", ""),
            toolset,
            locked_by: optional_str(&item, "locked_by", "lane")?,
            diverged: item.get("diverged").is_some_and(|v| !py_falsy(v)),
        });
    }
    Ok(ContinuityRecords {
        active_rule_paths,
        discovered_rules,
        session_grants,
        profile_audit,
        spans,
        usage_rows,
        lanes,
    })
}

/// `_parse_request_manifest_reference(snapshot)` (`:262`): absent or
/// `None` is no manifest; anything else must be a mapping whose schema
/// version this build reads and which names a manifest.
fn parse_request_manifest_reference(
    snapshot: &Map<String, Value>,
) -> Result<Option<Map<String, Value>>, ResumeError> {
    let reference = match snapshot.get("last_request_manifest") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(map)) => map,
        Some(other) => {
            return Err(ResumeError::ManifestSchema(format!(
                "last_request_manifest must be a mapping or absent, got {}",
                match other {
                    Value::Bool(_) => "bool",
                    Value::Number(number) if number.is_f64() => "float",
                    Value::Number(_) => "int",
                    Value::String(_) => "str",
                    Value::Array(_) => "list",
                    // `None` and a mapping were answered above.
                    Value::Null | Value::Object(_) => "dict",
                }
            )));
        }
    };
    crate::contracts::observability::read_manifest_schema_version(&Value::Object(
        reference.clone(),
    ))
    .map_err(|e| ResumeError::ManifestSchema(e.0))?;
    match reference.get("manifest_id") {
        Some(Value::String(id)) if !id.is_empty() => Ok(Some(reference.clone())),
        _ => Err(ResumeError::ManifestSchema(
            "last_request_manifest states no manifest_id; a reference without one addresses \
             nothing"
                .into(),
        )),
    }
}

/// `_parse_step_settings(snapshot)`.
fn parse_step_settings(snapshot: &Map<String, Value>) -> Result<Option<StepSettings>, ResumeError> {
    match snapshot.get("last_step_settings") {
        None | Some(Value::Null) => Ok(None),
        Some(value @ Value::Object(_)) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|e| refused(format!("last_step_settings is not a step's settings: {e}"))),
        Some(other) => Err(refused(format!(
            "last_step_settings must be a mapping or absent, got {}",
            json_type(other)
        ))),
    }
}

/// The non-empty strings of a list (`[p for p in raw if isinstance(p, str) and p]`).
fn path_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|p| p.as_str().filter(|p| !p.is_empty()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// `discovered_tools` of the continuity block (`:385-389`): the names and
/// the rows, as `restore_discovered_tools` reads them
/// (`context/manager.py:240-262`); any other entry is dropped.
fn parse_discovered_tools(snapshot: &Map<String, Value>) -> Result<Vec<RestoreRow>, ResumeError> {
    Ok(
        iterated(snapshot.get("discovered_tools"), "discovered_tools")?
            .into_iter()
            .filter_map(|row| match row {
                Value::String(name) => Some(RestoreRow::Name(name)),
                Value::Object(row) => Some(RestoreRow::Row {
                    name: row.get("name").and_then(Value::as_str).map(str::to_string),
                    last_used: row.get("last_used").and_then(Value::as_i64),
                    group: row.get("group").and_then(Value::as_str).map(str::to_string),
                    called: (row.get("called") == Some(&Value::Bool(false))).then_some(false),
                }),
                _ => None,
            })
            .collect(),
    )
}

/// The declared-file read-back (`:3978-4000`).
fn parse_pending_reads(snapshot: &Map<String, Value>) -> Result<PendingReadsState, ResumeError> {
    Ok(PendingReadsState {
        paths: path_list(snapshot.get("pending_read_paths")),
        satisfied: path_list(snapshot.get("pending_reads_satisfied"))
            .into_iter()
            .collect(),
        abandoned: path_list(snapshot.get("pending_reads_abandoned"))
            .into_iter()
            .collect(),
        forced_attempts: int_or(snapshot, "pending_reads_forced_attempts", 0)?,
    })
}

/// The pre-terminal self-verify latch and the extra turns it and the
/// pre-dispatch verify have spent (`:3883-3888`): `bool(...)` and `int(...)`
/// with the defaults of a snapshot that predates them.
fn parse_self_verify(
    snapshot: &Map<String, Value>,
) -> Result<crate::runtime::query::terminal::SelfVerifyState, ResumeError> {
    Ok(crate::runtime::query::terminal::SelfVerifyState {
        used: truthy(snapshot, "pre_terminal_self_verify_used"),
        extra_turns_used: int_or(snapshot, "self_verify_extra_turns_used", 0)?,
        // `:3891-3905`.
        pre_dispatch_used: truthy(snapshot, "pre_dispatch_terminal_verify_used"),
        candidate: match snapshot.get("terminal_candidate") {
            Some(Value::Object(candidate)) => Some(candidate.clone()),
            _ => None,
        },
        candidate_reveto_used: truthy(snapshot, "terminal_candidate_reveto_used"),
    })
}

/// The breaker's at-most-once notice latch and its pre-trip streak
/// (`:3930-3958`): only the string entries of a list; only a well-shaped
/// `{tool_name: str, error_class: str, count: int >= 0}` streak (a `bool`
/// count is refused like any other shape), anything else none.
fn parse_breaker(
    snapshot: &Map<String, Value>,
) -> (
    std::collections::BTreeSet<String>,
    Option<Map<String, Value>>,
) {
    let notified = string_entries(snapshot, "circuit_breaker_notified_tools")
        .into_iter()
        .collect();
    let streak = match snapshot.get("circuit_breaker_streak") {
        Some(Value::Object(raw)) => {
            let tool_name = raw.get("tool_name").and_then(Value::as_str);
            let error_class = raw.get("error_class").and_then(Value::as_str);
            // A JSON integer (never a float, never `true`) of zero or more.
            let count = raw.get("count").filter(|c| c.is_i64() || c.is_u64());
            match (tool_name, error_class, count) {
                (Some(tool_name), Some(error_class), Some(count))
                    if count.as_i64().is_none_or(|c| c >= 0) =>
                {
                    let mut streak = Map::new();
                    streak.insert("tool_name".into(), Value::from(tool_name));
                    streak.insert("error_class".into(), Value::from(error_class));
                    streak.insert("count".into(), count.clone());
                    Some(streak)
                }
                _ => None,
            }
        }
        _ => None,
    };
    (notified, streak)
}

/// The tool-precondition progress (`:3963-3977`): `int(...)` of each
/// counter, the last error only when it is a `str`.
fn parse_preconditions(
    snapshot: &Map<String, Value>,
) -> Result<crate::runtime::run_tool_preconditions::RunPreconditionState, ResumeError> {
    Ok(
        crate::runtime::run_tool_preconditions::RunPreconditionState {
            index: int_or(snapshot, "tool_precondition_index", 0)?,
            calls: int_or(snapshot, "tool_precondition_calls", 0)?,
            attempts: int_or(snapshot, "tool_precondition_attempts", 0)?,
            last_error: snapshot
                .get("tool_precondition_last_error")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
    )
}

/// `[IntentRecord.from_dict(item) for item in snapshot.get("open_intents")
/// or [] if isinstance(item, dict)]` (`:4187-4192`).
fn parse_open_intents(
    snapshot: &Map<String, Value>,
) -> Result<Vec<crate::runtime::intent::IntentRecord>, ResumeError> {
    Ok(iterated(snapshot.get("open_intents"), "open_intents")?
        .iter()
        .filter_map(Value::as_object)
        .map(|item| crate::runtime::intent::intent_from_dict(item))
        .collect())
}

/// The long-file convergence (`:4005-4062`).
fn parse_longfile(snapshot: &Map<String, Value>) -> Result<LongfileState, ResumeError> {
    let deltas = match snapshot.get("longfile_mutation_deltas") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|d| py_int(d, "longfile_mutation_deltas"))
            .collect::<Result<Vec<_>, _>>()?,
        _ => Vec::new(),
    };
    let truncated = match snapshot.get("longfile_truncated_paths") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|p| p.as_str().map(str::to_string))
            .collect(),
        _ => Default::default(),
    };
    let appends = match snapshot.get("longfile_appends_per_path") {
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(k, v)| match v {
                Value::Number(n) if n.is_i64() || n.is_u64() => n.as_i64().map(|v| (k.clone(), v)),
                _ => None,
            })
            .collect(),
        _ => Default::default(),
    };
    Ok(LongfileState {
        forced_appends: int_or(snapshot, "longfile_forced_appends", 0)?,
        forced_finalizes: int_or(snapshot, "longfile_forced_finalizes", 0)?,
        active_path: snapshot
            .get("longfile_active_path")
            .and_then(Value::as_str)
            .map(str::to_string),
        active_file_bytes: int_or(snapshot, "longfile_active_file_bytes", 0)?,
        active_file_lines: int_or(snapshot, "longfile_active_file_lines", 0)?,
        mutation_deltas: deltas,
        last_mutation_truncated: truthy(snapshot, "longfile_last_mutation_truncated"),
        finalized: truthy(snapshot, "longfile_finalized"),
        truncated_paths: truncated,
        appends_per_path: appends,
        salvage_seq: int_or(snapshot, "longfile_salvage_seq", 0)?,
        voluntary_seal_used: truthy(snapshot, "longfile_voluntary_seal_used"),
        ..LongfileState::default()
    })
}

/// The compaction block (`:3757-3768`).
fn parse_compaction(snapshot: &Map<String, Value>) -> Result<CompactionState, ResumeError> {
    let empty = Map::new();
    let compaction = match snapshot.get("compaction") {
        None => &empty,
        Some(Value::Object(map)) => map,
        Some(other) => return Err(no_get(other)),
    };
    // `set(...)` / `list(...)` of the value (absent is empty): a value that
    // does not iterate is the `TypeError` of iterating it.
    let strings = |key: &str| -> Result<Vec<String>, ResumeError> {
        Ok(match compaction.get(key) {
            None => Vec::new(),
            Some(value) => py_iter(value)?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map_or_else(|| crate::json_utils::marker::text(v), str::to_string)
                })
                .collect(),
        })
    };
    let mut failed = indexmap::IndexMap::new();
    match compaction.get("failed_anchor_keys") {
        None => {}
        Some(Value::Object(keys)) => {
            for (key, count) in keys {
                failed.insert(key.clone(), py_int(count, "failed_anchor_keys")?);
            }
        }
        // `dict(value)`: what does not iterate is a `TypeError`; an empty
        // sequence or string is an empty dict.
        Some(value) if !py_iter(value)?.is_empty() => {
            return Err(refused(format!(
                "dictionary update sequence element #0 is not a key and a value: {}",
                json_type(value)
            )));
        }
        Some(_) => {}
    }
    Ok(CompactionState {
        retry_count: int_or(compaction, "retry_count", 0)?,
        reactive_retry_count: int_or(compaction, "reactive_retry_count", 0)?,
        summarised_turn_ids: strings("summarised_turn_ids")?.into_iter().collect(),
        blob_refs_created: strings("blob_refs_created")?,
        failed_anchor_keys: failed,
    })
}

/// The string entries of a list field of the snapshot; nothing when the
/// field is missing or not a list.
fn string_entries(snapshot: &Map<String, Value>, key: &str) -> HashSet<String> {
    match snapshot.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => HashSet::new(),
    }
}

/// The snapshot's value of an unheld field, when it is not what a fresh
/// engine writes.
fn first_unheld(snapshot: &Map<String, Value>) -> Option<String> {
    for (key, default) in unheld_fields() {
        if let Some(value) = snapshot.get(key)
            && *value != default
            && !matches!((key, value), (_, Value::Null) if default.is_array() || default.is_object())
        {
            return Some(key.to_string());
        }
    }
    None
}

/// `await self._restore_provider_chain_position(snapshot)` (`:3555`): the
/// run put back on the chain rung it had reached, by a walk relative to
/// where the chain stands; the snapshot's model name is what the caller
/// applies to the config, returned. A refusal changes nothing the caller
/// has not been told of (the chain cursor is one-way, as in the reference).
async fn seat_provider_chain(
    engine: &QueryEngine,
    cx: &CallCx,
    snapshot: &Map<String, Value>,
) -> Result<String, ResumeError> {
    let persisted_model = match snapshot.get("model_name") {
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        _ => return Err(refused("snapshot is missing model_name")),
    };
    let advances = as_snapshot_count(snapshot.get("provider_chain_advances"));
    let walked = engine.with_state_host(|s| s.provider_chain_advances);
    match cx.ports().provider_chain.clone() {
        None if advances > 0 => {
            return Err(refused(
                "snapshot records a demoted provider but this engine has no provider chain to \
                 re-seat it on",
            ));
        }
        None => {}
        Some(chain) => {
            if walked > advances {
                return Err(refused(format!(
                    "snapshot records position {advances} but this run has already advanced to \
                     {walked}; the chain cursor does not rewind"
                )));
            }
            if advances > 0 {
                let rung = match snapshot.get("provider_chain_model_name") {
                    Some(Value::String(name)) if !name.is_empty() => name.clone(),
                    _ => return Err(refused("snapshot is missing provider_chain_model_name")),
                };
                let rung_repr = crate::contracts::config::python_str_repr(&rung);
                let seated_on = chain.current_model_name(cx).map_err(TurnError::from)?;
                // The walk is relative: forward by what is left between where
                // the chain stands and where the snapshot says it should be.
                for _ in walked..advances {
                    if !chain
                        .advance(cx, "snapshot_restore")
                        .await
                        .map_err(TurnError::from)?
                    {
                        return Err(refused(format!(
                            "provider chain is exhausted before reaching the snapshot rung \
                             {rung_repr}"
                        )));
                    }
                }
                if chain.current_model_name(cx).map_err(TurnError::from)? != rung {
                    return Err(refused(format!(
                        "provider chain does not contain the snapshot rung {rung_repr} at \
                         position {advances}"
                    )));
                }
                // `self.llm = chain.current()`: the whole provider moves.
                let llm = chain.current(cx).map_err(TurnError::from)?;
                engine.replace_llm(llm, None);
                engine.with_state_host(|s| {
                    s.provider_chain_advances = advances;
                    if seated_on != rung {
                        // Announced by the next drive (`_restored_model_change`).
                        s.restored_model_change = Some((seated_on, rung));
                    }
                });
            }
        }
    }
    Ok(persisted_model)
}

/// `await engine._restore_provider_chain_position(snapshot)` on its own
/// (`query_engine.py:3555`): the rung re-seated as the resume re-seats it,
/// and the snapshot's `model_name` applied to the engine's config.
pub async fn restore_provider_chain_position(
    engine: &QueryEngine,
    cx: &CallCx,
    snapshot: &Map<String, Value>,
) -> Result<String, ResumeError> {
    let persisted_model = seat_provider_chain(engine, cx, snapshot).await?;
    let mut config = (*engine.config()).clone();
    config.model_name = persisted_model.clone();
    engine.set_config(config);
    Ok(persisted_model)
}

/// `await engine.resume_from_snapshot(snapshot)`, on a snapshot already at
/// the current schema.
pub async fn resume_from_snapshot(
    engine: &QueryEngine,
    cx: &CallCx,
    snapshot: &Map<String, Value>,
) -> Result<ResumeOutcome, ResumeError> {
    resume_from_snapshot_with(engine, cx, snapshot, &[]).await
}

/// [`resume_from_snapshot`] for a host that hands some of the history's
/// messages as messages already (`Message.model_validate(m)` takes a `Message`
/// as it is): `given` lists `(index, message)` in ascending order of index, the
/// message is the history's own at that index and the value at that index of
/// the snapshot's `history` is not read.
pub async fn resume_from_snapshot_with(
    engine: &QueryEngine,
    cx: &CallCx,
    snapshot: &Map<String, Value>,
    given: &[(usize, std::sync::Arc<Message>)],
) -> Result<ResumeOutcome, ResumeError> {
    // `self.run_state.apply_snapshot(...)` reads the host's object: what
    // the host put on it is read in first, and what the restore puts in the
    // handle is written back to it when the restore ends.
    engine
        .run_state()
        .pull_from_host(cx)
        .map_err(|error| ResumeError::Turn(error.into()))?;
    let outcome = resume_pulled(engine, cx, snapshot, given).await;
    let pushed = engine.run_state().push_to_host(cx);
    let outcome = outcome?;
    pushed.map_err(|error| ResumeError::Turn(error.into()))?;
    Ok(outcome)
}

async fn resume_pulled(
    engine: &QueryEngine,
    cx: &CallCx,
    snapshot: &Map<String, Value>,
    given: &[(usize, std::sync::Arc<Message>)],
) -> Result<ResumeOutcome, ResumeError> {
    let config = engine.config();
    // The delivery binding (`:3655-3664`).
    let expected_delivery = config
        .verification_delivery
        .map_or(Value::Null, |d| Value::from(d.as_str()));
    if snapshot.get("verification_delivery") != Some(&expected_delivery) {
        return Err(refused(
            "verification delivery snapshot binding does not match engine",
        ));
    }
    // The run identity (`:3672-3690`).
    for field in IDENTITY_FIELDS {
        let expected = match *field {
            "run_id" => Value::from(config.run_id.clone()),
            "tenant_id" => Value::from(config.tenant_id.clone()),
            "session_id" => Value::from(config.session_id.clone()),
            "root_run_id" => Value::from(config.root_run_id.clone()),
            "parent_run_id" => config
                .parent_run_id
                .clone()
                .map_or(Value::Null, Value::from),
            _ => config.subagent_id.clone().map_or(Value::Null, Value::from),
        };
        match snapshot.get(*field) {
            None => {
                return Err(refused(format!(
                    "snapshot is missing the run identity field '{field}'"
                )));
            }
            Some(value) if *value != expected => {
                return Err(refused(format!(
                    "snapshot run identity does not match engine: '{field}'"
                )));
            }
            Some(_) => {}
        }
    }
    // The deadline clock (`:3694-3699`).
    let clock = engine.clock();
    let deadline = restore_deadline_clock(
        snapshot
            .get("run_started_epoch")
            .map_or_else(DeadlineValue::default, DeadlineValue::from_json),
        snapshot
            .get("run_deadline_elapsed_seconds")
            .map_or_else(DeadlineValue::default, DeadlineValue::from_json),
        clock.time(),
        clock.monotonic(),
    )
    .map_err(|e| ResumeError::Deadline(e.to_string()))?;
    // The tree ledger (`:3707-3717`).
    let persisted_run_state = match snapshot.get(RUN_SCOPED_STATE_SNAPSHOT_KEY) {
        Some(state @ Value::Object(map))
            if map.get("run_work_ledger").is_some_and(Value::is_object) =>
        {
            state.clone()
        }
        _ => {
            return Err(refused(format!(
                "snapshot is missing {RUN_SCOPED_STATE_SNAPSHOT_KEY}.run_work_ledger; a resumed \
                 run may not be granted a fresh tree work budget"
            )));
        }
    };
    // A counter the native engine could not count on from (the reference's
    // are unbounded integers), refused before anything else is read.
    check_counter_numbers(snapshot)?;
    // Every value that can refuse, parsed before the chain moves
    // (`:3725-3768`).
    // `[Message.model_validate(m) for m in snapshot.get("history", [])]`.
    let restored_history: HistorySnapshot = match snapshot.get("history") {
        None => HistorySnapshot::new(),
        Some(history) => {
            let mut kept = given.iter().peekable();
            let mut restored = HistorySnapshot::new();
            for (index, m) in py_iter(history)?.into_iter().enumerate() {
                if let Some((_, own)) = kept.next_if(|(at, _)| *at == index) {
                    restored.push(std::sync::Arc::clone(own));
                    continue;
                }
                let message = Message::from_json(m.clone()).map_err(|message| {
                    ResumeError::Validation(Box::new(ValidationRefusal {
                        module: "protocore.contracts.types",
                        class: "Message",
                        value: m,
                        message,
                    }))
                })?;
                restored.push(message);
            }
            restored
        }
    };
    let state_name = snapshot
        .get("state")
        .cloned()
        .unwrap_or_else(|| Value::from(LoopState::Pending.as_str()));
    let restored_state = state_name
        .as_str()
        .and_then(LoopState::parse)
        .ok_or_else(|| {
            refused(format!(
                "{} is not a valid LoopState",
                crate::json_utils::marker::text(&state_name)
            ))
        })?;
    let restored_turn_count = int_or(snapshot, "turn_count", 0)?;
    let restored_usage = match snapshot.get("usage") {
        None => TokenUsage::default(),
        Some(Value::Object(map)) => {
            let usage = TokenUsage::from_dict(map).map_err(|e| refused(e.to_string()))?;
            for (key, value) in usage.to_dict() {
                bounded(value.as_i64().unwrap_or(i64::MAX), &format!("usage {key}"))?;
            }
            usage
        }
        Some(other) => return Err(no_get(other)),
    };
    let restored_observed = int_or(snapshot, "last_observed_prompt_tokens", 0)?;
    let restored_anchor = parse_prompt_anchor(snapshot.get("prompt_anchor"));
    let restored_calibration = snapshot.get("token_estimate_calibration").cloned();
    let restored_calibration_model = snapshot.get("token_estimate_calibration_model").cloned();
    let continuity = parse_continuity(snapshot)?;
    let restored_manifest_reference = parse_request_manifest_reference(snapshot)?;
    let restored_step_settings = parse_step_settings(snapshot)?;
    let restored_compaction = parse_compaction(snapshot)?;
    let restored_interrupts =
        deserialise_interrupts(snapshot.get("pending_interrupts").unwrap_or(&Value::Null))
            .map_err(|e| {
                // `InterruptResolutionError` (a `ValueError`), as the
                // reference raises it.
                ResumeError::Turn(TurnError::Port(PortError::exception(
                    [
                        "protocore.contracts.interrupt.InterruptResolutionError",
                        "builtins.ValueError",
                        "builtins.Exception",
                    ],
                    e.0,
                )))
            })?;
    let restored_run_cause = match snapshot.get("run_cause") {
        Some(raw @ Value::Object(_)) => Some(
            serde_json::from_value::<RunCause>(raw.clone()).map_err(|e| {
                ResumeError::Validation(Box::new(ValidationRefusal {
                    module: "protocore.contracts.outcome",
                    class: "RunCause",
                    value: raw.clone(),
                    message: e.to_string(),
                }))
            })?,
        ),
        _ => None,
    };
    let restored_overhead = match snapshot.get("request_overhead_tokens_raw") {
        None => 0,
        Some(v) if crate::runtime::live_control::py_falsy(v) => 0,
        Some(v) => py_int(v, "request_overhead_tokens_raw")?,
    }
    .max(0);
    let restored_turns_since = int_or(snapshot, "turns_since_last_byte_adding_mutation", 0)?;
    let restored_cut_count = int_or(snapshot, "reasoning_length_cut_count", 0)?;
    // `int(snapshot.get("pointer_answer_repair_attempts", 0))` (`:3914`).
    let restored_pointer_attempts = int_or(snapshot, "pointer_answer_repair_attempts", 0)?;
    // `{str(k): int(v) for k, v in restored.items() if isinstance(v, int)
    // and not isinstance(v, bool)}` when a dict, else empty (`:4074-4083`).
    let restored_identical: Vec<(String, i64)> = match snapshot.get("identical_tool_counts") {
        Some(Value::Object(counts)) => counts
            .iter()
            .filter_map(|(fingerprint, count)| match count {
                Value::Number(n) if n.is_i64() || n.is_u64() => {
                    Some((fingerprint.clone(), n.as_i64().unwrap_or(i64::MAX)))
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    // `int(snapshot.get("loop_guard_nudge_count", 0))` (`:4084`).
    let restored_nudges = int_or(snapshot, "loop_guard_nudge_count", 0)?;
    // `int(snapshot.get("message_calls_admitted", 0))` and the carry flag
    // (`query_engine.py:4270-4271`).
    let restored_message_calls = int_or(snapshot, "message_calls_admitted", 0)?;
    let restored_message_carried = truthy(snapshot, "message_calls_carried");
    let restored_forced_attempts = match snapshot.get("terminal_call_forced_attempts") {
        None => 0,
        Some(v) if crate::runtime::live_control::py_falsy(v) => 0,
        Some(v) => py_int(v, "terminal_call_forced_attempts")?,
    };
    let discovered_tools = parse_discovered_tools(snapshot)?;
    let pending_reads = parse_pending_reads(snapshot)?;
    let preconditions = parse_preconditions(snapshot)?;
    let open_intents = parse_open_intents(snapshot)?;
    let longfile = parse_longfile(snapshot)?;
    let self_verify = parse_self_verify(snapshot)?;
    let (breaker_notified, breaker_streak) = parse_breaker(snapshot);
    // The reasoning effort, the settle latch and the tool-call ledger
    // (`:4125-4167`).
    let restored_efforts = parse_efforts(snapshot);
    let restored_ledger = parse_tool_call_ledger(snapshot)?;
    // `int(snapshot.get("last_heartbeat_ms", 0))` (`:3819`): a value
    // `int()` refuses is refused as the reference refuses it.
    let restored_heartbeat = int_or(snapshot, "last_heartbeat_ms", 0)?;
    // A field the native engine does not hold: restored only as a fresh
    // engine has it.
    if let Some(field) = first_unheld(snapshot) {
        return Err(ResumeError::Turn(TurnError::unbuilt(
            AREA,
            format!("resume_from_snapshot of a snapshot carrying {field}"),
        )));
    }

    // `await self._restore_provider_chain_position(snapshot)` (`:3776`).
    let persisted_model = seat_provider_chain(engine, cx, snapshot).await?;
    let mut new_config = (*config).clone();
    new_config.model_name = persisted_model;
    engine.set_config(new_config);

    // The mutations (`:3778-4263`).
    let terminal_mode = snapshot
        .get("terminal_call_forced_mode")
        .and_then(Value::as_str)
        .map(str::to_string);
    let background_ids: Vec<String> = match snapshot.get("background_task_ids") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|i| i.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    let queue = |key: &str| -> Vec<QueueEntry> {
        snapshot
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| i.as_object().cloned().map(QueueEntry::Dict))
                    .collect()
            })
            .unwrap_or_default()
    };
    let live_model = snapshot
        .get("live_model_name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let witnessed = assert_awaiting_is_witnessed(restored_state, restored_interrupts.len() as i64);
    if let Err(error) = witnessed {
        // `self.history = ...`, `forget_persisted_history()`, `self.state`,
        // `self.turn_count`, `self._pending_interrupts` (`:3775-3784`), then
        // `assert_awaiting_is_witnessed` raises (`:3791`): the reference
        // has assigned those when it refuses.
        engine.with_state_host(|s| {
            s.history.set(restored_history.clone());
            s.state = restored_state;
            s.turn_count = restored_turn_count;
            s.pending_interrupts = restored_interrupts;
        });
        engine.forget_persisted_history();
        return Err(ResumeError::UnwitnessedAwait(error.to_string()));
    }
    engine.with_state_host(|s| {
        s.history.set(restored_history.clone());
        s.state = restored_state;
        s.turn_count = restored_turn_count;
        s.pending_interrupts = restored_interrupts;
        s.resumed_background_task_ids = background_ids;
        s.total_usage = restored_usage;
        s.last_observed_prompt_tokens = restored_observed;
        s.dispatched_history = None;
        s.prompt_anchor = restored_anchor.and_then(|(model, prompt_tokens, prefix)| {
            (prefix as usize <= restored_history.len()).then(|| PromptAnchor {
                model,
                prompt_tokens,
                prefix: (0..prefix as usize)
                    .filter_map(|i| restored_history.get_shared(i).cloned())
                    .collect(),
            })
        });
        s.request_overhead_tokens_raw = restored_overhead;
        s.compaction_state = restored_compaction;
        if !snapshot.contains_key("verification") {
            s.verification_lifecycle = Default::default();
        }
        s.terminal_only_active = truthy(snapshot, "terminal_only_active");
        s.per_turn.terminal_call_forced = truthy(snapshot, "terminal_call_forced");
        s.per_turn.terminal_call_forced_attempts = restored_forced_attempts;
        s.per_turn.terminal_call_forced_mode = terminal_mode;
        s.run_started_epoch = deadline.epoch;
        s.run_started_monotonic = deadline.monotonic_anchor;
        s.turns_since_last_byte_adding_mutation = restored_turns_since;
        // `bool(snapshot.get("run_delegated", False))` (`:3867`).
        s.run_delegated = truthy(snapshot, "run_delegated");
        s.last_heartbeat_ms = restored_heartbeat;
        s.open_intents = open_intents;
        s.live_queues.steer = queue("steer_queue");
        s.live_queues.follow_up = queue("follow_up_queue");
        s.live_model_name = live_model;
        s.reasoning_length_cut_count = restored_cut_count;
        s.live_reasoning_effort = restored_efforts.live;
        // `bool(flag) if flag is not None else None` (`:4118-4124`).
        s.live_thinking_enabled = match snapshot.get("live_thinking_enabled") {
            None | Some(Value::Null) => None,
            Some(flag) => Some(!crate::runtime::live_control::py_falsy(flag)),
        };
        s.classified_reasoning_effort = restored_efforts.classified;
        s.reasoning_effort_classified = restored_efforts.classified_flag;
        s.run_settled_emitted = truthy(snapshot, "run_settled_emitted");
        s.tool_call_ledger = restored_ledger.entries;
        s.tool_call_ledger_seq = restored_ledger.seq;
        s.tool_call_ledger_truncated = truthy(snapshot, "tool_call_ledger_truncated");
        // `:3908-3919`.
        s.finalize_prose_gate_used = truthy(snapshot, "finalize_prose_gate_used");
        s.pointer_answer_repair_attempts = restored_pointer_attempts;
        s.pointer_answer_repair_released = truthy(snapshot, "pointer_answer_repair_released");
        s.identical_tool_counts = restored_identical;
        s.loop_guard_nudge_count = restored_nudges;
        // Only the string entries of a list (`:3924-3928`).
        s.circuit_broken_tools = match snapshot.get("circuit_broken_tools") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|i| i.as_str().map(str::to_string))
                .collect(),
            _ => Default::default(),
        };
        // Only the entries of a dict whose key is a string and whose value
        // is an int that is not a bool and is at least 2.
        s.circuit_breaker_trip_caps = match snapshot.get("circuit_breaker_trip_caps") {
            Some(Value::Object(caps)) => caps
                .iter()
                .filter_map(|(name, cap)| match cap {
                    Value::Number(n) if !n.is_f64() => {
                        n.as_i64().filter(|c| *c >= 2).map(|c| (name.clone(), c))
                    }
                    _ => None,
                })
                .collect(),
            _ => Default::default(),
        };
        // `{cid for cid in restored_refused if isinstance(cid, str)}` when
        // the value is a list, else empty; nothing is unreported after a
        // resume.
        s.refused_tool_call_ids = string_entries(snapshot, "refused_tool_call_ids")
            .into_iter()
            .collect();
        s.refused_calls_unreported = 0;
        s.run_cause = restored_run_cause;
        // `{str(x) for x in restored if isinstance(x, str)}` when the value
        // is a list, else empty (`:4062-4073`).
        s.pinned_tool_result_ids = string_entries(snapshot, "pinned_tool_result_ids");
        s.trimmed_tool_result_ids = string_entries(snapshot, "trimmed_tool_result_ids");
        s.compact_checkpoint = continuity
            .compact_checkpoint
            .map(crate::runtime::compact_checkpoint::SharedCheckpoint::new);
        let records = continuity.records;
        s.active_rule_paths = records.active_rule_paths;
        s.discovered_rules = records.discovered_rules;
        s.session_grants = records.session_grants;
        s.profile_audit = records.profile_audit;
        s.spans = records.spans;
        s.usage_rows = records.usage_rows;
        s.lanes = records.lanes;
        s.resumed_skill_catalog_sha256 = continuity.skill_catalog_block_sha256;
        s.last_step_settings = restored_step_settings;
        s.last_request_manifest = restored_manifest_reference;
        // `:4237-4245`.
        s.deferral.restored_deferred_groups = continuity.deferred_tool_groups;
        s.deferral.tool_deferral = None;
        s.deferral.tool_deferral_key = None;
        s.deferral.tool_group_rules_given = continuity.tool_group_rules_given.into_iter().collect();
        if !continuity.tool_group_rules_mark.is_empty() {
            s.deferral.tool_rules_mark = continuity.tool_group_rules_mark;
        }
        s.deferral.seeded_tool_names = Vec::new();
        s.deferral.pending_seed_tool_groups = Vec::new();
    });
    // The verification lifecycle (`:3838-3850`): the run identity was
    // checked above (a snapshot of another run is refused before anything
    // changes), so what is left is whether the lifecycle is bound to this
    // engine; one that is not resumes failed, with the reason.
    if let Some(stored) = snapshot.get("verification") {
        let lifecycle = crate::contracts::evidence::VerificationLifecycle::from_snapshot(stored);
        if engine.replace_verification_lifecycle(lifecycle).is_err() {
            engine.with_state_host(|s| {
                s.verification_lifecycle = crate::contracts::evidence::VerificationLifecycle {
                    state: crate::contracts::evidence::VerificationState::Failed,
                    restore_error: Some("verification snapshot run binding failed".into()),
                    ..Default::default()
                };
            });
        }
    }
    engine.forget_persisted_history();
    // The wind-down (`:4168-4182`): its state, then the notice put back in
    // front of a run that is still wound down.
    let soft_stop = crate::runtime::soft_stop::SoftStopState {
        cause: snapshot
            .get("soft_stop_cause")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .map(str::to_string),
        stage: snapshot
            .get("soft_stop_stage")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    };
    // `self.context_manager.restore_discovered_tools(..., replace=True)`
    // (`:4234`): a snapshot is the whole truth about the run it came from.
    engine
        .context_manager()
        .restore_discovered_tools(&discovered_tools, true);
    // `_reasoning_recovery_thinking_enabled` / `_reasoning_recovery_effort`
    // (`:4142-4149`): a bool and a string, anything else is no override.
    crate::runtime::query::recovery::set_reasoning_recovery(
        engine,
        crate::runtime::query::recovery::ReasoningRecovery {
            thinking_enabled: snapshot
                .get("reasoning_recovery_thinking_enabled")
                .and_then(Value::as_bool),
            effort: snapshot
                .get("reasoning_recovery_effort")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
    );
    let slots = engine.slots();
    slots.with_unwitnessed(|s: &mut crate::runtime::soft_stop::SoftStopState| *s = soft_stop);
    slots.with_unwitnessed(|s: &mut PendingReadsState| *s = pending_reads);
    slots.with_unwitnessed(|s: &mut crate::runtime::query::terminal::SelfVerifyState| {
        *s = self_verify;
    });
    // The rest of the round's slot is not in a snapshot and stays.
    slots.with_unwitnessed(|s: &mut crate::runtime::query::dispatch::RoundState| {
        s.circuit_breaker_notified_tools = breaker_notified;
        s.circuit_breaker_streak = breaker_streak;
        s.message_calls_admitted = restored_message_calls;
        s.message_calls_carried = restored_message_carried;
    });
    slots.with_unwitnessed(
        |s: &mut crate::runtime::run_tool_preconditions::RunPreconditionState| *s = preconditions,
    );
    slots.with_unwitnessed(|s: &mut LongfileState| {
        // What a snapshot does not carry stays (`_longfile_roles_warned`,
        // `_longfile_force_next_tool`).
        let kept = (s.roles_warned, s.force_next_tool.clone());
        *s = longfile;
        (s.roles_warned, s.force_next_tool) = kept;
    });
    crate::runtime::soft_stop::restore(engine);
    if truthy(snapshot, "stop_requested") {
        // Only ever set: `self._stop_requested.set()`.
        engine.stop_flag().set();
    }
    // The calibration (`:4082-4100`).
    let effective = engine.with_state_host(|s| {
        s.live_model_name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| engine.config().model_name.clone())
    });
    let baseline = engine.with_state_host(|s| s.token_estimate_calibration_baseline);
    let mut factor = baseline;
    if engine.rc().token_estimate_calibration_enabled
        && restored_calibration_model.as_ref().and_then(Value::as_str) == Some(effective.as_str())
        && let Some(Value::Number(n)) = &restored_calibration
        && let Some(value) = n.as_f64()
        && (1.0..=4.0).contains(&value)
    {
        factor = baseline.max(value);
    }
    engine.set_token_estimate_calibration(factor, &effective);
    // `if self.is_terminal: self.reset_reasoning_recovery()` (`:4150`).
    if crate::runtime::loop_state::is_terminal(engine.state()) {
        crate::runtime::query::recovery::reset_reasoning_recovery(engine);
    }
    // `self.run_state.apply_snapshot(persisted_run_state)` (`:4263`).
    let rc = engine.rc();
    let allowances = RcAllowances::new(
        Some(rc.max_subagent_runs_per_tree),
        Some(rc.max_total_tokens_per_tree),
    );
    engine
        .run_state()
        .apply_snapshot(&persisted_run_state, &allowances)
        .map_err(TurnError::from)?;
    Ok(ResumeOutcome {
        model_name: engine.config().model_name.clone(),
        token_estimate_calibration: factor,
    })
}
