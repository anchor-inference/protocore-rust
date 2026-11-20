// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/intent.py @ 5e0f073: durable tool
//! intent, the record a run writes BEFORE it calls a tool.
//!
//! The record carries an explicit lifecycle (`RESERVED`,
//! `PENDING_APPROVAL`, `DISPATCHED`, `PAUSED_ASK_USER`, `PAUSED_EXTERNAL`,
//! `SETTLED`) a
//! resumed run reads to tell "never started", "outcome unknown" and
//! "waiting for an answer" apart; `replay` stays beside it as the policy
//! that says whether repeating the tool is acceptable at all.

use std::collections::HashSet;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::{REPEAT_SAFE_ROLES, ToolRoleMap};
use crate::json_utils::encode::{DumpOptions, dumps_serde};
use crate::runtime::text_analysis::pystr;

/// The intent is reserved before the call.
pub const RESERVED: &str = "RESERVED";
/// The call waits for approval.
pub const PENDING_APPROVAL: &str = "PENDING_APPROVAL";
/// The call was dispatched.
pub const DISPATCHED: &str = "DISPATCHED";
/// The call paused to ask the user.
pub const PAUSED_ASK_USER: &str = "PAUSED_ASK_USER";
/// The call was handed to an executor outside the run (another machine),
/// which went away before it answered: a resumed run hands it to that
/// executor again rather than declaring the outcome unknown.
pub const PAUSED_EXTERNAL: &str = "PAUSED_EXTERNAL";
/// The call's outcome is settled.
pub const SETTLED: &str = "SETTLED";

/// `_STATES` (`intent.py:185`).
pub const STATES: [&str; 6] = [
    RESERVED,
    PENDING_APPROVAL,
    DISPATCHED,
    PAUSED_ASK_USER,
    PAUSED_EXTERNAL,
    SETTLED,
];
/// `_OUTCOMES` (`:188`).
pub const OUTCOMES: [&str; 3] = [OUTCOME_PENDING, OUTCOME_KNOWN, OUTCOME_UNKNOWN];

/// The outcome is not known yet.
pub const OUTCOME_PENDING: &str = "pending";
/// The outcome is known.
pub const OUTCOME_KNOWN: &str = "known";
/// The outcome was lost (the run stopped while the call ran).
pub const OUTCOME_UNKNOWN: &str = "unknown";

/// The call is never repeated on recovery.
pub const REPLAY_NEVER: &str = "never";
/// The call may be repeated on recovery.
pub const REPLAY_SAFE: &str = "safe";

/// How many hex digits of the SHA-256 a fingerprint keeps (`digest[:32]`).
const FINGERPRINT_HEX_DIGITS: usize = 32;
/// How many hex digits of a uuid an operation or reservation id keeps.
const ID_HEX_DIGITS: usize = 12;
const OPERATION_ID_PREFIX: &str = "op_";
const RESERVED_ID_PREFIX: &str = "res_";

/// `IntentPauseMismatch` (`:66`): a pause envelope disagrees with the
/// durable intent it claims to pause (a `ValueError` in the reference).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct IntentPauseMismatch(pub String);

/// `refuse_intent_when_disabled` (`:352`): `ValueError("intent_settlement_disabled")`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("intent_settlement_disabled")]
pub struct IntentSettlementDisabled;

/// `json.dumps(arguments, ensure_ascii=False, sort_keys=True, default=str)`
/// of a JSON value: the payload a fingerprint is built from.
pub fn fingerprint_payload(arguments: &Value) -> String {
    dumps_serde(
        arguments,
        DumpOptions {
            ensure_ascii: false,
            indent: None,
            sort_keys: true,
            separators: None,
        },
    )
}

/// `_fingerprint` (`:75`) over the payload text the caller dumped: the
/// first 32 hex digits of `sha256(f"{tool_name}\x00{payload}")`.
pub fn fingerprint_of_payload(tool_name: &str, payload: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(tool_name.as_bytes());
    hasher.update([0u8]);
    hasher.update(payload.as_bytes());
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    hex[..FINGERPRINT_HEX_DIGITS].to_owned()
}

/// `fingerprint_arguments(tool_name, arguments)` (`:85`) of a JSON value
/// (`None` is `null`).
pub fn fingerprint_arguments(tool_name: &str, arguments: &Value) -> String {
    fingerprint_of_payload(tool_name, &fingerprint_payload(arguments))
}

/// `IntentRecord` (`:96`): one durable record of "this run is about to
/// call this tool".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntentRecord {
    /// The operation's id.
    pub operation_id: String,
    /// The tool called.
    pub tool_name: String,
    /// The call's id.
    pub tool_call_id: String,
    /// The ids reserved for the call's results.
    pub reserved_result_ids: Vec<String>,
    /// `"never"` or `"safe"`.
    pub replay: String,
    /// Whether the call may be repeated on recovery.
    pub repeat_safe: bool,
    /// Its state (one of the state constants).
    pub state: String,
    /// What is known of its outcome (one of the outcome constants).
    pub outcome: String,
    /// The result, once settled.
    pub result: Option<String>,
    /// The fingerprint of the call's arguments.
    pub arguments_fingerprint: String,
    /// The fingerprint of the arguments when the call paused.
    pub pause_fingerprint: Option<String>,
    /// Whether the record was reported to the host.
    pub reported: bool,
    /// `_key`: the idempotency key a record read back carried.
    pub key: String,
}

impl IntentRecord {
    /// The dataclass defaults of the fields after `replay`.
    pub fn new(
        operation_id: impl Into<String>,
        tool_name: impl Into<String>,
        tool_call_id: impl Into<String>,
        reserved_result_ids: Vec<String>,
        replay: impl Into<String>,
    ) -> Self {
        Self {
            operation_id: operation_id.into(),
            tool_name: tool_name.into(),
            tool_call_id: tool_call_id.into(),
            reserved_result_ids,
            replay: replay.into(),
            repeat_safe: false,
            state: DISPATCHED.to_owned(),
            outcome: OUTCOME_PENDING.to_owned(),
            result: None,
            arguments_fingerprint: String::new(),
            pause_fingerprint: None,
            reported: false,
            key: String::new(),
        }
    }

    /// `idempotency_key` (`:115`).
    pub fn idempotency_key(&self) -> String {
        if !self.key.is_empty() {
            return self.key.clone();
        }
        format!("{}:{}", self.tool_call_id, self.arguments_fingerprint)
    }

    /// `repeat_is_safe` (`:128`).
    pub fn repeat_is_safe(&self) -> bool {
        self.repeat_safe
    }

    /// `outcome_is_unknown` (`:140`).
    pub fn outcome_is_unknown(&self) -> bool {
        self.state == SETTLED && self.outcome == OUTCOME_UNKNOWN
    }

    /// `to_dict()` (`:143`), in the reference's key order.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        let opt = |v: &Option<String>| v.clone().map_or(Value::Null, Value::String);
        out.insert(
            "operation_id".into(),
            Value::from(self.operation_id.clone()),
        );
        out.insert("tool_name".into(), Value::from(self.tool_name.clone()));
        out.insert(
            "tool_call_id".into(),
            Value::from(self.tool_call_id.clone()),
        );
        out.insert(
            "reserved_result_ids".into(),
            Value::from(self.reserved_result_ids.clone()),
        );
        out.insert("replay".into(), Value::from(self.replay.clone()));
        out.insert("repeat_safe".into(), Value::from(self.repeat_safe));
        out.insert("state".into(), Value::from(self.state.clone()));
        out.insert("outcome".into(), Value::from(self.outcome.clone()));
        out.insert("result".into(), opt(&self.result));
        out.insert(
            "arguments_fingerprint".into(),
            Value::from(self.arguments_fingerprint.clone()),
        );
        out.insert("pause_fingerprint".into(), opt(&self.pause_fingerprint));
        out.insert("reported".into(), Value::from(self.reported));
        out.insert(
            "idempotency_key".into(),
            Value::from(self.idempotency_key()),
        );
        out
    }
}

/// What `IntentRecord.from_dict` reads of one key: the host's reading of a
/// value of any type (`str(...)`, `bool(...)`, `isinstance(..., str)`), so
/// the binding can hand over Python's own answers for values JSON has no
/// word for.
pub trait IntentSource {
    /// `str(data.get(key, default))`.
    fn text(&self, key: &str, default: &str) -> String;
    /// `bool(data.get(key, False))`.
    fn truth(&self, key: &str) -> bool;
    /// `data.get(key)` when it is a `str`.
    fn string(&self, key: &str) -> Option<String>;
    /// `[str(item) for item in data.get(key) or []]`.
    fn texts(&self, key: &str) -> Vec<String>;
}

/// `IntentRecord.from_dict(data)` (`:161`): junk falls back to the
/// in-flight reading (`DISPATCHED`, `pending`, replay `safe`).
pub fn intent_from_dict(data: &dyn IntentSource) -> IntentRecord {
    let state = data.string("state");
    let outcome = data.string("outcome");
    let replay = if data.string("replay").as_deref() == Some(REPLAY_NEVER) {
        REPLAY_NEVER
    } else {
        REPLAY_SAFE
    };
    let mut record = IntentRecord::new(
        data.text("operation_id", ""),
        data.text("tool_name", ""),
        data.text("tool_call_id", ""),
        data.texts("reserved_result_ids"),
        replay,
    );
    record.repeat_safe = data.truth("repeat_safe");
    record.state = state
        .filter(|s| STATES.contains(&s.as_str()))
        .unwrap_or_else(|| DISPATCHED.to_owned());
    record.outcome = outcome
        .filter(|o| OUTCOMES.contains(&o.as_str()))
        .unwrap_or_else(|| OUTCOME_PENDING.to_owned());
    record.result = data.string("result");
    record.arguments_fingerprint = data.text("arguments_fingerprint", "");
    record.reported = data.truth("reported");
    record.pause_fingerprint = data.string("pause_fingerprint");
    if let Some(key) = data.string("idempotency_key").filter(|k| !k.is_empty()) {
        record.key = key;
    }
    record
}

/// A JSON object as an [`IntentSource`] (Python's truthiness and `str` of
/// the JSON values).
impl IntentSource for Map<String, Value> {
    fn text(&self, key: &str, default: &str) -> String {
        match self.get(key) {
            None => default.to_owned(),
            Some(value) => py_str(value),
        }
    }

    fn truth(&self, key: &str) -> bool {
        self.get(key).is_some_and(py_truth)
    }

    fn string(&self, key: &str) -> Option<String> {
        match self.get(key) {
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        }
    }

    fn texts(&self, key: &str) -> Vec<String> {
        match self.get(key) {
            Some(value) if py_truth(value) => match value {
                Value::Array(items) => items.iter().map(py_str).collect(),
                Value::Object(map) => map.keys().cloned().collect(),
                Value::String(s) => s.chars().map(String::from).collect(),
                // A number or `True` is not iterable: the reference raises
                // `TypeError`; the closest honest reading here is nothing.
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }
}

fn py_truth(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        other => fingerprint_payload(other),
    }
}

/// `_named_tools(names)` (`:191`).
pub fn named_tools(names: &str) -> HashSet<&str> {
    names
        .split(',')
        .map(pystr::strip)
        .filter(|item| !item.is_empty())
        .collect()
}

/// `replay_policy_for` over the operator's list
/// (`rc.intent_never_replay_tools`).
pub fn replay_policy_from(tool_name: &str, never_replay_tools: &str) -> &'static str {
    if named_tools(never_replay_tools).contains(tool_name) {
        REPLAY_NEVER
    } else {
        REPLAY_SAFE
    }
}

/// `replay_policy_for(tool_name, rc)` (`:195`).
pub fn replay_policy_for(tool_name: &str, rc: &LoopConstants) -> &'static str {
    replay_policy_from(tool_name, &rc.intent_never_replay_tools)
}

/// The operator's half of `repeat_is_safe_for`: the tool is on
/// `rc.intent_repeat_safe_tools`.
pub fn listed_repeat_safe(tool_name: &str, repeat_safe_tools: &str) -> bool {
    named_tools(repeat_safe_tools).contains(tool_name)
}

/// `repeat_is_safe_for(tool_name, rc, roles)` (`:199`).
pub fn repeat_is_safe_for(tool_name: &str, rc: &LoopConstants, roles: &ToolRoleMap) -> bool {
    if listed_repeat_safe(tool_name, &rc.intent_repeat_safe_tools) {
        return true;
    }
    roles.has_any_role(Some(tool_name), &REPEAT_SAFE_ROLES)
}

/// `f"{prefix}{uuid4().hex[:12]}"`.
fn minted(prefix: &str) -> String {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}{}", &hex[..ID_HEX_DIGITS])
}

/// `commit_intent(...)` (`:215`) with the fingerprint already computed
/// (`_fingerprint(tool_name, arguments)`), and `repeat_safe` as
/// [`repeat_is_safe_for`] answered it (the binding asks a host's role map
/// itself).
pub fn commit_intent_with(
    tool_name: &str,
    tool_call_id: &str,
    replay: &str,
    arguments_fingerprint: String,
    state: &str,
    repeat_safe: bool,
) -> IntentRecord {
    // `reserved` is minted before the operation id, as the reference does.
    let reserved = minted(RESERVED_ID_PREFIX);
    let mut record = IntentRecord::new(
        minted(OPERATION_ID_PREFIX),
        tool_name,
        tool_call_id,
        vec![reserved],
        replay,
    );
    record.repeat_safe = repeat_safe;
    record.state = state.to_owned();
    record.arguments_fingerprint = arguments_fingerprint;
    record
}

/// `commit_intent(tool_name=, tool_call_id=, rc=, arguments=, state=,
/// roles=)` (`:215`) of JSON arguments.
pub fn commit_intent(
    tool_name: &str,
    tool_call_id: &str,
    rc: &LoopConstants,
    arguments: &Value,
    state: &str,
    roles: &ToolRoleMap,
) -> IntentRecord {
    commit_intent_with(
        tool_name,
        tool_call_id,
        replay_policy_for(tool_name, rc),
        fingerprint_arguments(tool_name, arguments),
        state,
        repeat_is_safe_for(tool_name, rc, roles),
    )
}

/// `mark_pending_approval` (`:238`).
pub fn mark_pending_approval(intent: &mut IntentRecord) {
    if intent.state != SETTLED {
        intent.state = PENDING_APPROVAL.to_owned();
    }
}

/// `mark_dispatched` (`:245`).
pub fn mark_dispatched(intent: &mut IntentRecord) {
    if intent.state != SETTLED {
        intent.state = DISPATCHED.to_owned();
    }
}

/// `mark_paused_ask_user(intent, pause_payload=)` (`:252`), the payload's
/// fingerprint computed by the caller (`_fingerprint(tool_name, payload)`);
/// it is asked for only when the record is not settled.
pub fn mark_paused_ask_user(
    intent: &mut IntentRecord,
    pause_fingerprint: impl FnOnce(&str) -> String,
) {
    if intent.state != SETTLED {
        intent.state = PAUSED_ASK_USER.to_owned();
        intent.pause_fingerprint = Some(pause_fingerprint(&intent.tool_name));
    }
}

/// `mark_paused_external(intent)`: the executor the call was handed to
/// went away before it answered.
pub fn mark_paused_external(intent: &mut IntentRecord) {
    if intent.state != SETTLED {
        intent.state = PAUSED_EXTERNAL.to_owned();
    }
}

/// `settle_intent(intent, result=)` (`:264`).
pub fn settle_intent(intent: &mut IntentRecord, result: impl Into<String>) {
    intent.state = SETTLED.to_owned();
    intent.outcome = OUTCOME_KNOWN.to_owned();
    intent.result = Some(result.into());
}

/// `settle_unknown(intent)` (`:271`).
pub fn settle_unknown(intent: &mut IntentRecord) {
    intent.state = SETTLED.to_owned();
    intent.outcome = OUTCOME_UNKNOWN.to_owned();
    intent.result = None;
}

/// `unknown_outcome_text(intent, rc)` (`:279`).
pub fn unknown_outcome_text<'a>(intent: &IntentRecord, rc: &'a LoopConstants) -> &'a str {
    if intent.repeat_is_safe() {
        &rc.tool_result_unknown_outcome_repeatable_placeholder
    } else {
        &rc.tool_result_unknown_outcome_placeholder
    }
}

/// `assert_pause_matches(intent, tool_call_id=, tool_name=, arguments=)`
/// (`:286`). `arguments_fingerprint` is `_fingerprint(tool_name,
/// arguments)`, asked for only when `arguments is not None` and the record
/// carries a fingerprint; the caller passes `None` for `arguments=None`.
/// The messages quote with Python's `repr` of a `str`, given by `repr`.
pub fn assert_pause_matches(
    intent: &IntentRecord,
    tool_call_id: &str,
    tool_name: &str,
    arguments_fingerprint: Option<&dyn Fn() -> String>,
    repr: &dyn Fn(&str) -> String,
) -> Result<(), IntentPauseMismatch> {
    if intent.tool_call_id != tool_call_id {
        return Err(IntentPauseMismatch(format!(
            "paused tool call is not the recorded intent: intent holds {}, pause holds {}",
            repr(&intent.tool_call_id),
            repr(tool_call_id)
        )));
    }
    if intent.tool_name != tool_name {
        return Err(IntentPauseMismatch(format!(
            "paused tool call {} names tool {}, the recorded intent names {}",
            repr(tool_call_id),
            repr(tool_name),
            repr(&intent.tool_name)
        )));
    }
    if let Some(seen) = arguments_fingerprint
        && !intent.arguments_fingerprint.is_empty()
        && seen() != intent.arguments_fingerprint
    {
        return Err(IntentPauseMismatch(format!(
            "paused tool call {} carries arguments that differ from the recorded intent",
            repr(tool_call_id)
        )));
    }
    Ok(())
}

/// `find_intent(intents, tool_call_id)` (`:318`): the first record of the
/// call.
pub fn find_intent<'a, I>(intents: I, tool_call_id: &str) -> Option<usize>
where
    I: IntoIterator<Item = &'a IntentRecord>,
{
    intents
        .into_iter()
        .position(|item| item.tool_call_id == tool_call_id)
}

/// `orphaned_intents(intents, resolved_tool_call_ids=)` (`:325`): the
/// indices of the records left `DISPATCHED` with no result anywhere. Every
/// other state is left alone: `PENDING_APPROVAL`, `PAUSED_ASK_USER` and
/// `PAUSED_EXTERNAL` wait for something that has not arrived, and
/// `RESERVED` was recorded before anything was tried.
pub fn orphaned_intents<'a, I>(intents: I, resolved_tool_call_ids: &HashSet<String>) -> Vec<usize>
where
    I: IntoIterator<Item = &'a IntentRecord>,
{
    intents
        .into_iter()
        .enumerate()
        .filter(|(_, item)| is_orphaned(&item.state, &item.tool_call_id, resolved_tool_call_ids))
        .map(|(i, _)| i)
        .collect()
}

/// One record of `orphaned_intents`: left `DISPATCHED` and unresolved.
pub fn is_orphaned(
    state: &str,
    tool_call_id: &str,
    resolved_tool_call_ids: &HashSet<String>,
) -> bool {
    state == DISPATCHED && !resolved_tool_call_ids.contains(tool_call_id)
}

/// `should_dispatch(intent)` (`:345`).
pub fn should_dispatch(intent: Option<&IntentRecord>) -> bool {
    intent.is_none_or(|intent| intent.state != SETTLED)
}

/// `refuse_intent_when_disabled(enabled)` (`:352`).
pub fn refuse_intent_when_disabled(enabled: bool) -> Result<(), IntentSettlementDisabled> {
    if enabled {
        Ok(())
    } else {
        Err(IntentSettlementDisabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rc() -> LoopConstants {
        LoopConstants::default()
    }

    fn repr(text: &str) -> String {
        format!("'{text}'")
    }

    #[test]
    fn fingerprint_is_sorted_unescaped_json() {
        // json.dumps({"b": 1, "a": "é"}, ensure_ascii=False, sort_keys=True)
        assert_eq!(
            fingerprint_payload(&json!({"b": 1, "a": "é"})),
            "{\"a\": \"é\", \"b\": 1}"
        );
        // hashlib.sha256(b"Send\x00{}").hexdigest()[:32]
        let expected: String = Sha256::digest(b"Send\x00{}")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(fingerprint_arguments("Send", &json!({})), expected[..32]);
        assert_eq!(fingerprint_payload(&Value::Null), "null");
    }

    #[test]
    fn a_fresh_record_is_in_flight_with_its_key() {
        let record = commit_intent(
            "Send",
            "c1",
            &rc(),
            &json!({"x": 1}),
            DISPATCHED,
            &ToolRoleMap::default(),
        );
        assert_eq!(record.state, DISPATCHED);
        assert_eq!(record.outcome, OUTCOME_PENDING);
        assert!(record.operation_id.starts_with(OPERATION_ID_PREFIX));
        assert_eq!(
            record.operation_id.len(),
            OPERATION_ID_PREFIX.len() + ID_HEX_DIGITS
        );
        assert_eq!(record.reserved_result_ids.len(), 1);
        assert_eq!(
            record.idempotency_key(),
            format!("c1:{}", fingerprint_arguments("Send", &json!({"x": 1})))
        );
    }

    #[test]
    fn junk_reads_back_as_in_flight() {
        let mut data = Map::new();
        data.insert("state".into(), json!("bogus"));
        data.insert("outcome".into(), json!(3));
        data.insert("replay".into(), json!("never"));
        data.insert("reserved_result_ids".into(), json!([1, "x"]));
        data.insert("idempotency_key".into(), json!("k"));
        let record = intent_from_dict(&data);
        assert_eq!(record.state, DISPATCHED);
        assert_eq!(record.outcome, OUTCOME_PENDING);
        assert_eq!(record.replay, REPLAY_NEVER);
        assert_eq!(record.reserved_result_ids, ["1", "x"]);
        assert_eq!(record.idempotency_key(), "k");
        assert_eq!(intent_from_dict(&record.to_dict()), record);
    }

    #[test]
    fn transitions_stop_at_settled() {
        let mut record = IntentRecord::new("op", "Send", "c", vec![], REPLAY_SAFE);
        mark_pending_approval(&mut record);
        assert_eq!(record.state, PENDING_APPROVAL);
        mark_paused_ask_user(&mut record, |_| "fp".into());
        assert_eq!(record.pause_fingerprint.as_deref(), Some("fp"));
        settle_unknown(&mut record);
        assert!(record.outcome_is_unknown());
        mark_dispatched(&mut record);
        assert_eq!(record.state, SETTLED);
        assert!(!should_dispatch(Some(&record)));
        assert!(should_dispatch(None));
    }

    #[test]
    fn a_pause_naming_another_call_is_refused() {
        let record = IntentRecord::new("op", "Send", "c", vec![], REPLAY_SAFE);
        let err = assert_pause_matches(&record, "d", "Send", None, &repr).unwrap_err();
        assert_eq!(
            err.0,
            "paused tool call is not the recorded intent: intent holds 'c', pause holds 'd'"
        );
        assert!(assert_pause_matches(&record, "c", "Send", Some(&|| "x".into()), &repr).is_ok());
    }

    #[test]
    fn named_tools_strip_and_skip_blanks() {
        let names = named_tools(" Read , ,Grep\t");
        assert!(names.contains("Read") && names.contains("Grep"));
        assert_eq!(names.len(), 2);
    }
}
