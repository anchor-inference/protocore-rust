// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Attempt ledger types and outcome computation.

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerOutcome {
    Completed,
    Partial,
    Failed,
    Unknown,
}

/// What kind of thing a declared deliverable is.
pub const DELIVERABLE_KINDS: [&str; 3] = ["file", "directory", "artifact_id"];

/// A subagent's own self-classification, recorded but not trusted blindly.
pub const SELF_REPORTED_STATUSES: [&str; 4] = ["success", "partial", "failure", "unknown"];

/// The runtime's auto-classification of an attempt, orthogonal to the self-report.
pub const RUNTIME_ATTEMPT_STATUSES: [&str; 4] = [
    "succeeded",
    "failed_max_iter",
    "failed_provider",
    "failed_other",
];

fn require_member(value: &str, allowed: &[&str], field: &str) -> Result<(), String> {
    if allowed.contains(&value) {
        return Ok(());
    }
    Err(format!(
        "{field} must be one of {}",
        allowed
            .iter()
            .map(|item| format!("'{item}'"))
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

fn require_min_length(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{field} should have at least 1 character"));
    }
    Ok(())
}

fn require_max_length(value: &str, limit: usize, field: &str) -> Result<(), String> {
    if value.chars().count() > limit {
        return Err(format!("{field} should have at most {limit} characters"));
    }
    Ok(())
}

fn require_non_negative(value: i64, field: &str) -> Result<(), String> {
    if value < 0 {
        return Err(format!("{field} must be greater than or equal to 0"));
    }
    Ok(())
}

fn require_sha256(value: &str, field: &str) -> Result<(), String> {
    if value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Ok(());
    }
    Err(format!("{field} should match '^[a-f0-9]{{64}}$'"))
}

/// A file, directory or artifact a subagent claims to have created or modified.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverableDeclaration {
    pub path: String,
    #[serde(default = "file_kind")]
    pub kind: String,
    #[serde(default = "true_default")]
    pub required: bool,
    #[serde(default)]
    pub min_size_bytes: Option<i64>,
    #[serde(default)]
    pub sha256_expected: Option<String>,
    #[serde(default)]
    pub declared_by_agent: String,
    #[serde(default = "utc_now")]
    pub declared_at: DateTime<Utc>,
    #[serde(default)]
    pub summary: Option<String>,
}

impl DeliverableDeclaration {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: file_kind(),
            required: true,
            min_size_bytes: None,
            sha256_expected: None,
            declared_by_agent: String::new(),
            declared_at: utc_now(),
            summary: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        require_min_length(&self.path, "path")?;
        require_member(&self.kind, &DELIVERABLE_KINDS, "kind")?;
        if let Some(size) = self.min_size_bytes {
            require_non_negative(size, "min_size_bytes")?;
        }
        if let Some(expected) = &self.sha256_expected {
            require_sha256(expected, "sha256_expected")?;
        }
        if let Some(summary) = &self.summary {
            require_max_length(summary, 400, "summary")?;
        }
        Ok(())
    }
}

fn file_kind() -> String {
    "file".into()
}
fn true_default() -> bool {
    true
}
fn utc_now() -> DateTime<Utc> {
    crate::contracts::types::utc_now()
}

/// The result of independently verifying a declared deliverable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationRecord {
    #[serde(default = "utc_now")]
    pub when: DateTime<Utc>,
    pub deliverable_path: String,
    pub exists: bool,
    #[serde(default)]
    pub size_bytes: Option<i64>,
    #[serde(default)]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub valid_by_schema: Option<bool>,
    #[serde(default)]
    pub schema_kind: Option<String>,
    #[serde(default = "workspace_stat")]
    pub verifier_id: String,
    #[serde(default)]
    pub error: Option<String>,
}

impl VerificationRecord {
    pub fn new(deliverable_path: impl Into<String>, exists: bool) -> Self {
        Self {
            when: utc_now(),
            deliverable_path: deliverable_path.into(),
            exists,
            size_bytes: None,
            content_hash: None,
            valid_by_schema: None,
            schema_kind: None,
            verifier_id: workspace_stat(),
            error: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        require_min_length(&self.deliverable_path, "deliverable_path")?;
        if let Some(size) = self.size_bytes {
            require_non_negative(size, "size_bytes")?;
        }
        if let Some(hash) = &self.content_hash {
            require_sha256(hash, "content_hash")?;
        }
        if let Some(error) = &self.error {
            require_max_length(error, 500, "error")?;
        }
        Ok(())
    }
}

fn workspace_stat() -> String {
    "workspace_stat".into()
}

/// One subagent attempt within a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptRecord {
    pub agent_id: String,
    #[serde(default)]
    pub parent_call_id: Option<String>,
    #[serde(default = "utc_now")]
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub iteration_count: i64,
    #[serde(default = "unknown_status")]
    pub self_reported_status: String,
    #[serde(default)]
    pub runtime_status: Option<String>,
    #[serde(default)]
    pub deliverables_touched: Vec<String>,
    #[serde(default)]
    pub failure_class: Option<String>,
}

impl AttemptRecord {
    pub fn new(agent_id: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            parent_call_id: None,
            started_at: utc_now(),
            ended_at: None,
            iteration_count: 0,
            self_reported_status: unknown_status(),
            runtime_status: None,
            deliverables_touched: Vec::new(),
            failure_class: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        require_min_length(&self.agent_id, "agent_id")?;
        require_non_negative(self.iteration_count, "iteration_count")?;
        require_member(
            &self.self_reported_status,
            &SELF_REPORTED_STATUSES,
            "self_reported_status",
        )?;
        if let Some(status) = &self.runtime_status {
            require_member(status, &RUNTIME_ATTEMPT_STATUSES, "runtime_status")?;
        }
        Ok(())
    }
}

fn unknown_status() -> String {
    "unknown".into()
}

fn deserialize_declarations<'de, D>(
    deserializer: D,
) -> Result<IndexMap<String, DeliverableDeclaration>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    match value {
        Value::Null => Ok(IndexMap::new()),
        // The natural shape on the wire from a subagent's answer is a list.
        // An entry that names no path is not a declaration at all, so it is
        // passed over rather than failing the batch it arrived in; an entry
        // that does name one is held to the whole declaration contract.
        Value::Array(items) => {
            let mut map = IndexMap::new();
            for item in items {
                let names_a_path = item
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|path| !path.is_empty());
                if !names_a_path {
                    continue;
                }
                let declaration: DeliverableDeclaration =
                    serde_json::from_value(item).map_err(serde::de::Error::custom)?;
                map.insert(declaration.path.clone(), declaration);
            }
            Ok(map)
        }
        Value::Object(obj) => {
            let mut map = IndexMap::new();
            for (key, item) in obj {
                let d: DeliverableDeclaration =
                    serde_json::from_value(item).map_err(serde::de::Error::custom)?;
                map.insert(key, d);
            }
            Ok(map)
        }
        other => Err(serde::de::Error::custom(format!(
            "declared_deliverables expected map or list, got {other}"
        ))),
    }
}

/// Per-run ledger of declarations, attempts, and verifications.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AttemptLedger {
    pub run_id: String,
    #[serde(default, deserialize_with = "deserialize_declarations")]
    pub declared_deliverables: IndexMap<String, DeliverableDeclaration>,
    #[serde(default)]
    pub attempts: Vec<AttemptRecord>,
    #[serde(default)]
    pub verifications: Vec<VerificationRecord>,
    #[serde(skip)]
    declared_order: IndexMap<String, (String, i64)>,
}

impl AttemptLedger {
    pub fn new(run_id: impl Into<String>) -> Self {
        Self {
            run_id: run_id.into(),
            ..Default::default()
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        require_min_length(&self.run_id, "run_id")?;
        for declaration in self.declared_deliverables.values() {
            declaration.validate()?;
        }
        for attempt in &self.attempts {
            attempt.validate()?;
        }
        for verification in &self.verifications {
            verification.validate()?;
        }
        Ok(())
    }

    pub fn declare(
        &mut self,
        declaration: DeliverableDeclaration,
        order: Option<i64>,
        group: Option<&str>,
    ) {
        let path = declaration.path.clone();
        if order.is_none() {
            self.declared_deliverables.insert(path.clone(), declaration);
            self.declared_order.shift_remove(&path);
            return;
        }
        let order = order.unwrap();
        let group_key = group.unwrap_or("").to_string();
        let prev = self.declared_order.get(&path).cloned();
        if prev
            .as_ref()
            .is_none_or(|(g, idx)| g != &group_key || order >= *idx)
        {
            self.declared_deliverables.insert(path.clone(), declaration);
            self.declared_order.insert(path, (group_key, order));
        }
    }

    pub fn record_attempt(&mut self, record: AttemptRecord) {
        self.attempts.push(record);
    }

    pub fn record_verification(&mut self, record: VerificationRecord) {
        self.verifications.push(record);
    }

    pub fn latest_verification_for(&self, path: &str) -> Option<&VerificationRecord> {
        self.verifications
            .iter()
            .rev()
            .find(|r| r.deliverable_path == path)
    }

    pub fn required_declarations(&self) -> Vec<&DeliverableDeclaration> {
        self.declared_deliverables
            .values()
            .filter(|d| d.required)
            .collect()
    }

    pub fn required_verified_exists(&self) -> bool {
        self.required_declarations().into_iter().all(|d| {
            self.latest_verification_for(&d.path)
                .is_some_and(|v| v.exists)
        })
    }

    pub fn required_verified_valid(&self) -> bool {
        self.required_declarations().into_iter().all(|d| {
            self.latest_verification_for(&d.path)
                .is_some_and(|v| v.valid_by_schema != Some(false))
        })
    }

    pub fn unresolved_required_count(&self) -> usize {
        self.declared_deliverables
            .values()
            .filter(|d| d.required)
            .filter(|d| {
                self.latest_verification_for(&d.path)
                    .is_none_or(|v| !v.exists)
            })
            .count()
    }

    pub fn declarations_by_agent(&self, agent_id: &str) -> Vec<&DeliverableDeclaration> {
        self.declared_deliverables
            .values()
            .filter(|d| d.declared_by_agent == agent_id)
            .collect()
    }

    pub fn any_self_reported_success(&self) -> bool {
        self.attempts
            .iter()
            .any(|a| a.self_reported_status == "success")
    }

    pub fn any_partial_deliverable_exists(&self) -> bool {
        self.declared_deliverables.values().any(|d| {
            self.latest_verification_for(&d.path)
                .is_some_and(|v| v.exists)
        })
    }

    pub fn compute_outcome(&self) -> LedgerOutcome {
        if self.declared_deliverables.is_empty() {
            return LedgerOutcome::Unknown;
        }
        let has_required = !self.required_declarations().is_empty();
        if has_required && self.required_verified_exists() && self.required_verified_valid() {
            return LedgerOutcome::Completed;
        }
        if !has_required
            && self.declared_deliverables.values().all(|d| {
                self.latest_verification_for(&d.path)
                    .is_some_and(|v| v.exists && v.valid_by_schema != Some(false))
            })
        {
            return LedgerOutcome::Completed;
        }
        if self.any_self_reported_success() && self.any_partial_deliverable_exists() {
            return LedgerOutcome::Partial;
        }
        LedgerOutcome::Failed
    }

    pub fn model_dump_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn model_validate_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(path: &str, required: bool) -> DeliverableDeclaration {
        DeliverableDeclaration {
            path: path.into(),
            kind: "file".into(),
            required,
            min_size_bytes: None,
            sha256_expected: None,
            declared_by_agent: String::new(),
            declared_at: utc_now(),
            summary: None,
        }
    }

    #[test]
    fn no_declarations_unknown() {
        let ledger = AttemptLedger::new("r1");
        assert_eq!(ledger.compute_outcome(), LedgerOutcome::Unknown);
    }

    #[test]
    fn declared_vocabularies_and_bounds_are_enforced() {
        let mut declaration = decl("/a", true);
        declaration.kind = "socket".into();
        assert_eq!(
            declaration.validate().unwrap_err(),
            "kind must be one of 'file', 'directory', 'artifact_id'"
        );

        let mut blank = decl("", true);
        blank.kind = "file".into();
        assert_eq!(
            blank.validate().unwrap_err(),
            "path should have at least 1 character"
        );

        let mut hashed = decl("/a", true);
        hashed.sha256_expected = Some("NOTAHASH".into());
        assert!(hashed.validate().unwrap_err().contains("sha256_expected"));
        hashed.sha256_expected = Some("a".repeat(64));
        assert!(hashed.validate().is_ok());

        let mut wordy = decl("/a", true);
        wordy.summary = Some("x".repeat(401));
        assert_eq!(
            wordy.validate().unwrap_err(),
            "summary should have at most 400 characters"
        );

        let mut attempt = AttemptRecord::new("agent");
        attempt.self_reported_status = "maybe".into();
        assert!(
            attempt
                .validate()
                .unwrap_err()
                .contains("self_reported_status")
        );
        attempt.self_reported_status = "success".into();
        attempt.runtime_status = Some("exploded".into());
        assert!(attempt.validate().unwrap_err().contains("runtime_status"));
        attempt.runtime_status = Some("failed_max_iter".into());
        assert!(attempt.validate().is_ok());

        let mut verification = VerificationRecord::new("/a", true);
        verification.size_bytes = Some(-1);
        assert!(verification.validate().unwrap_err().contains("size_bytes"));

        assert_eq!(
            AttemptLedger::new("").validate().unwrap_err(),
            "run_id should have at least 1 character"
        );
    }

    #[test]
    fn a_wire_batch_keeps_the_entries_that_name_a_path() {
        let ledger: AttemptLedger = serde_json::from_value(serde_json::json!({
            "run_id": "r",
            "declared_deliverables": [
                {"path": "a.html", "declared_by_agent": "coder"},
                {"nopath": 1},
                5,
                {"path": ""},
            ],
        }))
        .unwrap();
        assert_eq!(
            ledger.declared_deliverables.keys().collect::<Vec<_>>(),
            vec!["a.html"]
        );
        assert!(
            serde_json::from_value::<AttemptLedger>(serde_json::json!({
                "run_id": "r",
                "declared_deliverables": [{"path": "a.html", "bogus": 1}],
            }))
            .is_err()
        );
    }

    #[test]
    fn ledger_queries_answer_from_the_latest_verification() {
        let mut ledger = AttemptLedger::new("r1");
        ledger.declare(decl("/a", true), None, None);
        ledger.declare(decl("/b", false), None, None);
        assert!(ledger.latest_verification_for("/a").is_none());
        assert_eq!(
            ledger
                .required_declarations()
                .iter()
                .map(|d| d.path.as_str())
                .collect::<Vec<_>>(),
            vec!["/a"]
        );
        assert!(!ledger.any_partial_deliverable_exists());
        assert!(!ledger.any_self_reported_success());

        ledger.record_verification(VerificationRecord::new("/a", false));
        ledger.record_verification(VerificationRecord::new("/a", true));
        assert!(ledger.latest_verification_for("/a").unwrap().exists);
        assert!(ledger.any_partial_deliverable_exists());

        let mut attempt = AttemptRecord::new("coder");
        attempt.self_reported_status = "success".into();
        ledger.record_attempt(attempt);
        assert!(ledger.any_self_reported_success());
    }

    #[test]
    fn required_present_completed() {
        let mut ledger = AttemptLedger::new("r1");
        ledger.declare(decl("/a", true), None, None);
        ledger.record_verification(VerificationRecord {
            when: utc_now(),
            deliverable_path: "/a".into(),
            exists: true,
            size_bytes: Some(1),
            content_hash: None,
            valid_by_schema: None,
            schema_kind: None,
            verifier_id: "workspace_stat".into(),
            error: None,
        });
        assert_eq!(ledger.compute_outcome(), LedgerOutcome::Completed);
    }
}
