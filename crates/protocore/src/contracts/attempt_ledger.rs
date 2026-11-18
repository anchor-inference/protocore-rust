// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/attempt_ledger.py @ 5e0f073.
//!
//! The attempt ledger records what artifacts a subagent attempt **declared**
//! it created or modified, and independently verifies their existence before
//! the run finalizes. It is per-run state, mutated by the orchestrator and
//! serialized into the execution report; it never crosses run boundaries.

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::contracts::types::Timestamp;
use crate::contracts::types::{ContractModel, lax};

/// The longest `DeliverableDeclaration.summary`, in characters.
pub const DECLARATION_SUMMARY_MAX_CHARS: usize = 400;
/// The longest `VerificationRecord.error`, in characters.
pub const VERIFICATION_ERROR_MAX_CHARS: usize = 500;
/// The length of a SHA-256 hex digest.
const SHA256_HEX_LEN: usize = 64;
/// `VerificationRecord.verifier_id` when nothing else is named.
pub const DEFAULT_VERIFIER_ID: &str = "workspace_stat";

/// What kind of thing a declared deliverable is (`DeliverableKind`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeliverableKind {
    #[default]
    File,
    Directory,
    ArtifactId,
}

/// A subagent's own self-classification, recorded but not trusted blindly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SelfReportedStatus {
    Success,
    Partial,
    Failure,
    #[default]
    Unknown,
}

/// The runtime's auto-classification of an attempt, orthogonal to the self-report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RuntimeAttemptStatus {
    Succeeded,
    FailedMaxIter,
    FailedProvider,
    FailedOther,
}

/// The final outcome computed from declarations and verifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LedgerOutcome {
    Completed,
    Partial,
    Failed,
    Unknown,
}

fn default_true() -> bool {
    true
}

fn default_verifier_id() -> String {
    DEFAULT_VERIFIER_ID.to_owned()
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == SHA256_HEX_LEN
        && value
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'))
}

fn require_min_len(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{field}: String should have at least 1 character"));
    }
    Ok(())
}

fn require_max_chars(value: Option<&str>, limit: usize, field: &str) -> Result<(), String> {
    match value {
        Some(text) if text.chars().count() > limit => Err(format!(
            "{field}: String should have at most {limit} characters"
        )),
        _ => Ok(()),
    }
}

fn require_non_negative(value: Option<i64>, field: &str) -> Result<(), String> {
    match value {
        Some(number) if number < 0 => Err(format!(
            "{field}: Input should be greater than or equal to 0"
        )),
        _ => Ok(()),
    }
}

fn require_digest(value: Option<&str>, field: &str) -> Result<(), String> {
    match value {
        Some(text) if !is_sha256_hex(text) => Err(format!(
            "{field}: String should match pattern '^[a-f0-9]{{64}}$'"
        )),
        _ => Ok(()),
    }
}

/// A file, directory or artifact a subagent claims to have created or modified.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct DeliverableDeclaration {
    /// Workspace-relative path or artifact id.
    pub path: String,
    #[serde(default)]
    pub kind: DeliverableKind,
    /// When true, the run cannot be `completed` unless this verifies as existing.
    #[serde(default = "default_true", deserialize_with = "lax::boolean")]
    pub required: bool,
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub min_size_bytes: Option<i64>,
    #[serde(default)]
    pub sha256_expected: Option<String>,
    /// Agent id that produced the declaration; filled by the runtime.
    #[serde(default)]
    pub declared_by_agent: String,
    #[serde(default = "Timestamp::now_utc")]
    pub declared_at: Timestamp,
    #[serde(default)]
    pub summary: Option<String>,
}

impl DeliverableDeclaration {
    /// A declaration of `path` with every other field at its default.
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            kind: DeliverableKind::File,
            required: true,
            min_size_bytes: None,
            sha256_expected: None,
            declared_by_agent: String::new(),
            declared_at: Timestamp::now_utc(),
            summary: None,
        }
    }

    /// The field constraints the reference declares.
    fn check_fields(&self) -> Result<(), String> {
        require_min_len(&self.path, "path")?;
        require_non_negative(self.min_size_bytes, "min_size_bytes")?;
        require_digest(self.sha256_expected.as_deref(), "sha256_expected")?;
        require_max_chars(
            self.summary.as_deref(),
            DECLARATION_SUMMARY_MAX_CHARS,
            "summary",
        )
    }
}

/// The result of independently verifying a declared deliverable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct VerificationRecord {
    #[serde(default = "Timestamp::now_utc")]
    pub when: Timestamp,
    pub deliverable_path: String,
    #[serde(deserialize_with = "lax::boolean")]
    pub exists: bool,
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub size_bytes: Option<i64>,
    #[serde(default)]
    pub content_hash: Option<String>,
    /// Content validation result; `None` when no schema-level check ran.
    #[serde(default, deserialize_with = "lax::opt_boolean")]
    pub valid_by_schema: Option<bool>,
    #[serde(default)]
    pub schema_kind: Option<String>,
    #[serde(default = "default_verifier_id")]
    pub verifier_id: String,
    #[serde(default)]
    pub error: Option<String>,
}

impl VerificationRecord {
    /// A record of `deliverable_path` with every optional field at its default.
    pub fn new(deliverable_path: impl Into<String>, exists: bool) -> Self {
        Self {
            when: Timestamp::now_utc(),
            deliverable_path: deliverable_path.into(),
            exists,
            size_bytes: None,
            content_hash: None,
            valid_by_schema: None,
            schema_kind: None,
            verifier_id: default_verifier_id(),
            error: None,
        }
    }

    /// The field constraints the reference declares.
    fn check_fields(&self) -> Result<(), String> {
        require_min_len(&self.deliverable_path, "deliverable_path")?;
        require_non_negative(self.size_bytes, "size_bytes")?;
        require_digest(self.content_hash.as_deref(), "content_hash")?;
        require_max_chars(self.error.as_deref(), VERIFICATION_ERROR_MAX_CHARS, "error")
    }
}

/// One subagent attempt within a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct AttemptRecord {
    pub agent_id: String,
    #[serde(default)]
    pub parent_call_id: Option<String>,
    #[serde(default = "Timestamp::now_utc")]
    pub started_at: Timestamp,
    #[serde(default)]
    pub ended_at: Option<Timestamp>,
    #[serde(default, deserialize_with = "lax::int")]
    pub iteration_count: i64,
    #[serde(default)]
    pub self_reported_status: SelfReportedStatus,
    #[serde(default)]
    pub runtime_status: Option<RuntimeAttemptStatus>,
    #[serde(default)]
    pub deliverables_touched: Vec<String>,
    #[serde(default)]
    pub failure_class: Option<String>,
}

impl AttemptRecord {
    /// The field constraints the reference declares.
    fn check_fields(&self) -> Result<(), String> {
        require_min_len(&self.agent_id, "agent_id")?;
        require_non_negative(Some(self.iteration_count), "iteration_count")
    }
}

/// The per-run ledger of declarations, attempts and verifications.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct AttemptLedger {
    pub run_id: String,
    /// Keyed by path; a JSON list of declarations is read into this map,
    /// the last entry for a path winning and an entry without a path dropped.
    #[serde(default, deserialize_with = "declarations_from_json")]
    pub declared_deliverables: IndexMap<String, DeliverableDeclaration>,
    #[serde(default)]
    pub attempts: Vec<AttemptRecord>,
    #[serde(default)]
    pub verifications: Vec<VerificationRecord>,
    /// Batch order of an ordered declaration, per path (`_declared_order`, private).
    #[serde(skip)]
    declared_order: IndexMap<String, (String, i64)>,
}

impl PartialEq for AttemptLedger {
    /// Pydantic compares private attributes too.
    fn eq(&self, other: &Self) -> bool {
        self.run_id == other.run_id
            && self.declared_deliverables == other.declared_deliverables
            && self.attempts == other.attempts
            && self.verifications == other.verifications
            && self.declared_order == other.declared_order
    }
}

fn declarations_from_json<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<IndexMap<String, DeliverableDeclaration>, D::Error> {
    use serde::de::Error as _;
    let raw = Value::deserialize(deserializer)?;
    let entries: Vec<(String, Value)> = match raw {
        Value::Array(items) => {
            let mut keyed: IndexMap<String, Value> = IndexMap::new();
            for item in items {
                if let Some(path) = item.get("path").and_then(Value::as_str)
                    && !path.is_empty()
                {
                    keyed.insert(path.to_owned(), item.clone());
                }
            }
            keyed.into_iter().collect()
        }
        Value::Object(map) => map.into_iter().collect(),
        _ => return Err(D::Error::custom("Input should be a valid dictionary")),
    };
    entries
        .into_iter()
        .map(|(key, value)| {
            serde_json::from_value::<DeliverableDeclaration>(value)
                .map(|declaration| (key, declaration))
                .map_err(D::Error::custom)
        })
        .collect()
}

impl AttemptLedger {
    /// An empty ledger for `run_id`.
    pub fn new(run_id: impl Into<String>) -> Self {
        Self {
            run_id: run_id.into(),
            declared_deliverables: IndexMap::new(),
            attempts: Vec::new(),
            verifications: Vec::new(),
            declared_order: IndexMap::new(),
        }
    }

    /// The field constraints the reference declares, nested models included.
    fn check_fields(&self) -> Result<(), String> {
        require_min_len(&self.run_id, "run_id")?;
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

    /// Record a declared deliverable. With `order`, a declaration in the
    /// same `group` with a higher order already recorded for the path wins;
    /// a different group or no order replaces it.
    pub fn declare(
        &mut self,
        declaration: DeliverableDeclaration,
        order: Option<i64>,
        group: Option<&str>,
    ) {
        let path = declaration.path.clone();
        let Some(order) = order else {
            self.declared_deliverables.insert(path.clone(), declaration);
            self.declared_order.shift_remove(&path);
            return;
        };
        let group_key = group.unwrap_or("").to_owned();
        let replaces = match self.declared_order.get(&path) {
            None => true,
            Some((previous_group, previous_order)) => {
                *previous_group != group_key || order >= *previous_order
            }
        };
        if replaces {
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
            .find(|record| record.deliverable_path == path)
    }

    pub fn required_declarations(&self) -> Vec<&DeliverableDeclaration> {
        self.declared_deliverables
            .values()
            .filter(|declaration| declaration.required)
            .collect()
    }

    /// Whether every required declaration's latest verification says it exists.
    pub fn required_verified_exists(&self) -> bool {
        self.required_declarations().iter().all(|declaration| {
            self.latest_verification_for(&declaration.path)
                .is_some_and(|latest| latest.exists)
        })
    }

    /// Whether every required declaration is verified and no schema check failed.
    pub fn required_verified_valid(&self) -> bool {
        self.required_declarations().iter().all(|declaration| {
            self.latest_verification_for(&declaration.path)
                .is_some_and(|latest| latest.valid_by_schema != Some(false))
        })
    }

    /// Required declarations not yet verified as existing.
    pub fn unresolved_required_count(&self) -> usize {
        self.required_declarations()
            .iter()
            .filter(|declaration| {
                !self
                    .latest_verification_for(&declaration.path)
                    .is_some_and(|latest| latest.exists)
            })
            .count()
    }

    /// Every declaration made by `agent_id`, in insertion order.
    pub fn declarations_by_agent(&self, agent_id: &str) -> Vec<&DeliverableDeclaration> {
        self.declared_deliverables
            .values()
            .filter(|declaration| declaration.declared_by_agent == agent_id)
            .collect()
    }

    pub fn any_self_reported_success(&self) -> bool {
        self.attempts
            .iter()
            .any(|attempt| attempt.self_reported_status == SelfReportedStatus::Success)
    }

    pub fn any_partial_deliverable_exists(&self) -> bool {
        self.declared_deliverables.values().any(|declaration| {
            self.latest_verification_for(&declaration.path)
                .is_some_and(|latest| latest.exists)
        })
    }

    /// The run's outcome from declarations and verifications.
    pub fn compute_outcome(&self) -> LedgerOutcome {
        if self.declared_deliverables.is_empty() {
            return LedgerOutcome::Unknown;
        }
        let has_required = !self.required_declarations().is_empty();
        if has_required && self.required_verified_exists() && self.required_verified_valid() {
            return LedgerOutcome::Completed;
        }
        if !has_required
            && self.declared_deliverables.values().all(|declaration| {
                self.latest_verification_for(&declaration.path)
                    .is_some_and(|latest| latest.exists && latest.valid_by_schema != Some(false))
            })
        {
            return LedgerOutcome::Completed;
        }
        if self.any_self_reported_success() && self.any_partial_deliverable_exists() {
            return LedgerOutcome::Partial;
        }
        LedgerOutcome::Failed
    }
}

impl ContractModel for DeliverableDeclaration {
    fn validate(&self) -> Result<(), String> {
        self.check_fields()
    }
}

impl ContractModel for VerificationRecord {
    fn validate(&self) -> Result<(), String> {
        self.check_fields()
    }
}

impl ContractModel for AttemptRecord {
    fn validate(&self) -> Result<(), String> {
        self.check_fields()
    }
}

impl ContractModel for AttemptLedger {
    fn validate(&self) -> Result<(), String> {
        self.check_fields()
    }
}
