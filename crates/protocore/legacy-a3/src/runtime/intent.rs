// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Intent commit and replay policy for mutating tools.

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::runtime_constants::RuntimeConstants;

/// Whether a tool may be replayed after a crash mid-call.
pub const REPLAY_NEVER: &str = "never";
pub const REPLAY_SAFE: &str = "safe";

pub const STATUS_OPEN: &str = "open";
pub const STATUS_SETTLED: &str = "settled";
pub const STATUS_INTERRUPTED: &str = "interrupted";

/// One committed intent to run a mutating tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentRecord {
    pub operation_id: String,
    pub tool_name: String,
    pub tool_call_id: String,
    pub reserved_result_ids: Vec<String>,
    pub replay: String,
    pub status: String,
    pub result: Option<String>,
}

impl IntentRecord {
    /// The fields in declaration order, which is the order a dump prints them.
    pub fn to_map(&self) -> IndexMap<String, Value> {
        let mut out = IndexMap::new();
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
        out.insert("status".into(), Value::from(self.status.clone()));
        out.insert(
            "result".into(),
            match &self.result {
                Some(text) => Value::from(text.clone()),
                None => Value::Null,
            },
        );
        out
    }

    pub fn settle(&mut self, result: &str) {
        self.status = STATUS_SETTLED.to_string();
        self.result = Some(result.to_string());
    }

    pub fn interrupt(&mut self) {
        self.status = STATUS_INTERRUPTED.to_string();
        self.result = Some(STATUS_INTERRUPTED.to_string());
    }
}

/// Whether a tool may be replayed, read off the constants snapshot.
pub fn replay_policy_for(tool_name: &str, rc: &RuntimeConstants) -> String {
    let never: Vec<&str> = rc
        .intent_never_replay_tools
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect();
    if never.contains(&tool_name) {
        REPLAY_NEVER.to_string()
    } else {
        REPLAY_SAFE.to_string()
    }
}

/// Build the record a dispatch commits before it runs the tool.
///
/// The two identifiers are the caller's to mint: the reference derives them
/// from a fresh uuid, which is the one thing this cannot do without a source of
/// randomness the pure crate does not own.
pub fn commit_intent(
    tool_name: &str,
    tool_call_id: &str,
    operation_id: &str,
    reserved_result_id: &str,
    rc: &RuntimeConstants,
) -> Option<IntentRecord> {
    if !rc.intent_settlement_enabled {
        return None;
    }
    Some(IntentRecord {
        operation_id: operation_id.to_string(),
        tool_name: tool_name.to_string(),
        tool_call_id: tool_call_id.to_string(),
        reserved_result_ids: vec![reserved_result_id.to_string()],
        replay: replay_policy_for(tool_name, rc),
        status: STATUS_OPEN.to_string(),
        result: None,
    })
}

/// Whether an intent still authorises its dispatch.
pub fn should_dispatch(intent: Option<&IntentRecord>) -> bool {
    match intent {
        None => true,
        Some(record) => record.status == STATUS_OPEN,
    }
}

/// Whether a crash left this call in the one state that must not be retried.
pub fn should_skip_never_replay(intent: Option<&IntentRecord>) -> bool {
    match intent {
        None => false,
        Some(record) => record.status == STATUS_INTERRUPTED && record.replay == REPLAY_NEVER,
    }
}

/// A crash mid-never becomes a synthetic interruption; mid-safe stays open.
pub fn resume_open_intents(intents: &mut [IntentRecord]) {
    for item in intents.iter_mut() {
        if item.status != STATUS_OPEN {
            continue;
        }
        if item.replay == REPLAY_NEVER {
            item.interrupt();
        }
    }
}

pub fn refuse_intent_when_disabled(enabled: bool) -> Result<(), String> {
    if enabled {
        Ok(())
    } else {
        Err("intent_settlement_disabled".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(replay: &str, status: &str) -> IntentRecord {
        IntentRecord {
            operation_id: "op".into(),
            tool_name: "Write".into(),
            tool_call_id: "toolu_1".into(),
            reserved_result_ids: vec!["res".into()],
            replay: replay.into(),
            status: status.into(),
            result: None,
        }
    }

    #[test]
    fn a_named_tool_is_never_replayed() {
        let mut rc = RuntimeConstants::default();
        rc.intent_never_replay_tools = "Write, Bash".into();
        assert_eq!(replay_policy_for("Bash", &rc), REPLAY_NEVER);
        assert_eq!(replay_policy_for("Read", &rc), REPLAY_SAFE);
    }

    #[test]
    fn a_disabled_settlement_commits_nothing() {
        let mut rc = RuntimeConstants::default();
        rc.intent_settlement_enabled = false;
        assert!(commit_intent("Write", "t", "op", "res", &rc).is_none());
        rc.intent_settlement_enabled = true;
        let committed = commit_intent("Write", "t", "op", "res", &rc).expect("intent");
        assert_eq!(committed.status, STATUS_OPEN);
        assert_eq!(committed.reserved_result_ids, vec!["res".to_string()]);
    }

    #[test]
    fn a_resume_interrupts_only_the_never_replay_calls() {
        let mut intents = vec![
            record(REPLAY_NEVER, STATUS_OPEN),
            record(REPLAY_SAFE, STATUS_OPEN),
            record(REPLAY_NEVER, STATUS_SETTLED),
        ];
        resume_open_intents(&mut intents);
        assert_eq!(intents[0].status, STATUS_INTERRUPTED);
        assert_eq!(intents[1].status, STATUS_OPEN);
        assert_eq!(intents[2].status, STATUS_SETTLED);
        assert!(should_skip_never_replay(Some(&intents[0])));
        assert!(should_dispatch(Some(&intents[1])));
        assert!(should_dispatch(None));
    }

    #[test]
    fn a_dump_keeps_the_declared_field_order() {
        let keys: Vec<String> = record(REPLAY_SAFE, STATUS_OPEN)
            .to_map()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys[0], "operation_id");
        assert_eq!(keys[6], "result");
    }
}
