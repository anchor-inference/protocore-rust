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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

fn file_kind() -> String {
    "file".into()
}
fn true_default() -> bool {
    true
}
fn utc_now() -> DateTime<Utc> {
    Utc::now()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

fn workspace_stat() -> String {
    "workspace_stat".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
        Value::Array(items) => {
            let mut map = IndexMap::new();
            for item in items {
                let d: DeliverableDeclaration =
                    serde_json::from_value(item).map_err(serde::de::Error::custom)?;
                map.insert(d.path.clone(), d);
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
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

    pub fn declare(
        &mut self,
        declaration: DeliverableDeclaration,
        order: Option<i64>,
        group: Option<&str>,
    ) {
        let path = declaration.path.clone();
        if order.is_none() {
            self.declared_deliverables.insert(path.clone(), declaration);
            self.declared_order.remove(&path);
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
