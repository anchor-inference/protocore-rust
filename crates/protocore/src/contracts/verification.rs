// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed verification contracts.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

fn utc_now() -> DateTime<Utc> {
    Utc::now()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    Inline,
    Artifact,
    Both,
}
impl DeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Artifact => "artifact",
            Self::Both => "both",
        }
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "inline" => Ok(Self::Inline),
            "artifact" => Ok(Self::Artifact),
            "both" => Ok(Self::Both),
            other => Err(format!("invalid DeliveryMode: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationMode {
    Shadow,
    Warn,
    Enforce,
}
impl VerificationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
            Self::Warn => "warn",
            Self::Enforce => "enforce",
        }
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "shadow" => Ok(Self::Shadow),
            "warn" => Ok(Self::Warn),
            "enforce" => Ok(Self::Enforce),
            other => Err(format!("invalid VerificationMode: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationDelivery {
    Optimistic,
    Gated,
}
impl VerificationDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Optimistic => "optimistic",
            Self::Gated => "gated",
        }
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "optimistic" => Ok(Self::Optimistic),
            "gated" => Ok(Self::Gated),
            other => Err(format!("invalid VerificationDelivery: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VerificationCheckStatus {
    #[serde(rename = "pass")]
    Passed,
    #[serde(rename = "fail")]
    Failed,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "skip")]
    Skipped,
}
impl VerificationCheckStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "pass",
            Self::Failed => "fail",
            Self::Error => "error",
            Self::Skipped => "skip",
        }
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "pass" => Ok(Self::Passed),
            "fail" => Ok(Self::Failed),
            "error" => Ok(Self::Error),
            "skip" => Ok(Self::Skipped),
            other => Err(format!("invalid VerificationCheckStatus: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationSeverity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}
impl VerificationSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "info" => Ok(Self::Info),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "critical" => Ok(Self::Critical),
            other => Err(format!("invalid VerificationSeverity: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseDecision {
    Release,
    Warn,
    Block,
}
impl ReleaseDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Warn => "warn",
            Self::Block => "block",
        }
    }
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "release" => Ok(Self::Release),
            "warn" => Ok(Self::Warn),
            "block" => Ok(Self::Block),
            other => Err(format!("invalid ReleaseDecision: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationState {
    NotRequested,
    Executing,
    CandidateReady,
    Verifying,
    RepairRequested,
    Pickup,
    Released,
    Warned,
    Blocked,
    Failed,
    Cancelled,
    BudgetExhausted,
}

impl VerificationState {
    pub const ALL: [Self; 12] = [
        Self::NotRequested,
        Self::Executing,
        Self::CandidateReady,
        Self::Verifying,
        Self::RepairRequested,
        Self::Pickup,
        Self::Released,
        Self::Warned,
        Self::Blocked,
        Self::Failed,
        Self::Cancelled,
        Self::BudgetExhausted,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::Executing => "executing",
            Self::CandidateReady => "candidate_ready",
            Self::Verifying => "verifying",
            Self::RepairRequested => "repair_requested",
            Self::Pickup => "pickup",
            Self::Released => "released",
            Self::Warned => "warned",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::BudgetExhausted => "budget_exhausted",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        Self::ALL
            .iter()
            .copied()
            .find(|s| s.as_str() == value)
            .ok_or_else(|| format!("invalid VerificationState: {value}"))
    }
}

pub fn terminal_verification_states() -> HashSet<VerificationState> {
    HashSet::from([
        VerificationState::Released,
        VerificationState::Warned,
        VerificationState::Blocked,
        VerificationState::Failed,
        VerificationState::Cancelled,
        VerificationState::BudgetExhausted,
    ])
}

pub fn is_terminal_verification_state(state: VerificationState) -> bool {
    terminal_verification_states().contains(&state)
}

fn allowed_transitions(from: VerificationState) -> HashSet<VerificationState> {
    use VerificationState::*;
    match from {
        NotRequested => HashSet::from([Executing, Cancelled]),
        Executing => HashSet::from([CandidateReady, Pickup, Failed, Cancelled, BudgetExhausted]),
        CandidateReady => HashSet::from([
            Verifying, Released, Warned, Blocked, Pickup, Failed, Cancelled,
        ]),
        Verifying => HashSet::from([
            RepairRequested, Released, Warned, Blocked, Pickup, Failed, Cancelled, BudgetExhausted,
        ]),
        RepairRequested => HashSet::from([Executing, Pickup, Failed, Cancelled, BudgetExhausted]),
        Pickup => HashSet::from([
            Executing, CandidateReady, Verifying, RepairRequested, Failed, Cancelled, BudgetExhausted,
        ]),
        Released | Warned | Blocked | Failed | Cancelled | BudgetExhausted => HashSet::new(),
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid VerificationState transition: {from} → {to}")]
pub struct InvalidVerificationTransitionError {
    pub from: String,
    pub to: String,
}

pub fn assert_verification_transition(
    from: VerificationState,
    to: VerificationState,
) -> Result<(), InvalidVerificationTransitionError> {
    if from == to {
        return Ok(());
    }
    if allowed_transitions(from).contains(&to) {
        return Ok(());
    }
    Err(InvalidVerificationTransitionError {
        from: from.as_str().into(),
        to: to.as_str().into(),
    })
}

fn nonempty_id(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty() || value.trim() != value {
        return Err(format!("{field} must be a non-padded, non-empty identifier"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequirementsManifest {
    pub revision: String,
    #[serde(default)]
    pub requirements: HashMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactDeclaration {
    pub artifact_id: String,
    pub reference: String,
    pub media_type: String,
    #[serde(default)]
    pub size_bytes: i64,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CitationSpan {
    pub claim_id: String,
    pub evidence_record_id: String,
    #[serde(default)]
    pub start_offset: i64,
    #[serde(default)]
    pub end_offset: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunTreeOrigin {
    pub run_id: String,
    pub root_run_id: String,
    pub depth: i64,
    #[serde(default)]
    pub parent_run_id: Option<String>,
    #[serde(default)]
    pub subagent_id: Option<String>,
}

impl RunTreeOrigin {
    pub fn validate(&self) -> Result<(), String> {
        nonempty_id(&self.run_id, "evidence origin run_id")?;
        nonempty_id(&self.root_run_id, "evidence origin root_run_id")?;
        if self.depth < 0 {
            return Err("evidence origin depth must not be negative".into());
        }
        if self.run_id == self.root_run_id {
            if self.parent_run_id.is_some() || self.subagent_id.is_some() {
                return Err("root evidence origin must not declare an immediate parent".into());
            }
            if self.depth != 0 {
                return Err("root evidence origin must declare depth 0".into());
            }
        } else {
            match (&self.parent_run_id, &self.subagent_id) {
                (Some(p), Some(s)) if nonempty_id(p, "parent").is_ok() && nonempty_id(s, "subagent").is_ok() => {
                    if p == &self.run_id {
                        return Err(
                            "descendant evidence origin must not declare itself as immediate parent"
                                .into(),
                        );
                    }
                }
                _ => {
                    return Err(
                        "descendant evidence origin must declare non-padded, non-empty immediate parent and subagent_id"
                            .into(),
                    );
                }
            }
            if self.depth == 0 {
                return Err("descendant evidence origin must declare a depth below the root".into());
            }
        }
        Ok(())
    }

    pub fn belongs_to_root(&self, run_id: &str) -> bool {
        self.root_run_id == run_id
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub record_id: String,
    pub origin: RunTreeOrigin,
    pub producer_id: String,
    pub producer_revision: String,
    pub subject_id: String,
    pub subject_reference: String,
    pub digest: String,
    #[serde(default = "utc_now")]
    pub observed_at: DateTime<Utc>,
    #[serde(default)]
    pub metadata: HashMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceProducerBinding {
    pub producer_id: String,
    pub producer_revision: String,
}

impl EvidenceProducerBinding {
    pub fn validate(&self) -> Result<(), String> {
        nonempty_id(&self.producer_id, "producer_id")?;
        nonempty_id(&self.producer_revision, "producer_revision")?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InheritedEvidencePrefix {
    pub source_id: String,
    pub record_ids: Vec<String>,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceLedger {
    pub ledger_id: String,
    pub attempt_owner: RunTreeOrigin,
    #[serde(default)]
    pub records: Vec<EvidenceRecord>,
    #[serde(default)]
    pub inherited: Option<InheritedEvidencePrefix>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceLedgerReference {
    pub ledger_id: String,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateBundle {
    pub candidate_id: String,
    pub run_id: String,
    #[serde(default)]
    pub generation_attempt: i64,
    #[serde(default)]
    pub content_reference: Option<String>,
    #[serde(default)]
    pub content_blocks: Vec<Value>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactDeclaration>,
    pub requirements: RequirementsManifest,
    pub evidence_ledger: EvidenceLedgerReference,
    #[serde(default)]
    pub citations: Vec<CitationSpan>,
    pub delivery_mode: DeliveryMode,
    #[serde(default)]
    pub reader_capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationCheckSelector {
    pub check_id: String,
    pub revision: String,
    #[serde(default)]
    pub accepted_artifact_types: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationExecutionBindingReference {
    pub binding_id: String,
    pub binding_digest: String,
    pub provider_id: String,
    pub provider_contract_revision: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedVerificationCheck {
    pub check_id: String,
    pub selector_revision: String,
    #[serde(default)]
    pub accepted_artifact_types: Vec<String>,
    pub tool_id: String,
    pub tool_revision: String,
    pub tool_schema_digest: String,
    #[serde(default)]
    pub settings_digest: String,
    pub capability_contract_revision: String,
    pub execution_binding: VerificationExecutionBindingReference,
    pub deterministic: bool,
    pub idempotent: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationExecutionPlan {
    pub checks: Vec<ResolvedVerificationCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedVerificationBinding {
    pub profile_id: String,
    pub profile_revision: String,
    pub profile_checks: Vec<VerificationCheckSelector>,
    pub execution_plan: VerificationExecutionPlan,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationBudget {
    pub max_repair_cycles: i64,
    pub max_tokens: i64,
    pub max_duration_ms: i64,
    pub max_cost_microunits: i64,
    pub max_concurrency: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationProfile {
    pub profile_id: String,
    pub revision: String,
    pub enabled: bool,
    pub mode: VerificationMode,
    pub delivery: VerificationDelivery,
    #[serde(default)]
    pub checks: Vec<VerificationCheckSelector>,
    pub budget: VerificationBudget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationFinding {
    pub code: String,
    pub severity: VerificationSeverity,
    #[serde(default)]
    pub evidence_record_ids: Vec<String>,
    #[serde(default)]
    pub citation_spans: Vec<CitationSpan>,
    #[serde(default)]
    pub repair_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationResourceUse {
    #[serde(default)]
    pub tokens: i64,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub cost_microunits: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationCheckResult {
    pub check_id: String,
    pub revision: String,
    pub status: VerificationCheckStatus,
    pub severity: VerificationSeverity,
    #[serde(default)]
    pub findings: Vec<VerificationFinding>,
    pub deterministic: bool,
    pub idempotent: bool,
    pub resource_use: VerificationResourceUse,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub report_id: String,
    pub candidate_id: String,
    pub profile_id: String,
    pub profile_revision: String,
    pub results: Vec<VerificationCheckResult>,
    pub decision: ReleaseDecision,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateReleasedProjection {
    pub candidate_id: String,
    pub report_id: String,
    pub decision: ReleaseDecision,
    #[serde(default)]
    pub content_reference: Option<String>,
    #[serde(default)]
    pub content_blocks: Vec<Value>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactDeclaration>,
    #[serde(default)]
    pub citations: Vec<CitationSpan>,
    pub evidence_ledger: EvidenceLedgerReference,
    pub delivery_mode: DeliveryMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationLifecycle {
    #[serde(default = "not_requested")]
    pub state: VerificationState,
    #[serde(default)]
    pub ledger: Option<EvidenceLedger>,
    #[serde(default)]
    pub candidate: Option<CandidateBundle>,
    #[serde(default)]
    pub report: Option<VerificationReport>,
    #[serde(default)]
    pub repair_cycles: i64,
    #[serde(default)]
    pub restore_error: Option<String>,
}

fn not_requested() -> VerificationState {
    VerificationState::NotRequested
}

#[allow(dead_code)]
fn _unused_uuid() -> String {
    Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_origin_ok() {
        let o = RunTreeOrigin {
            run_id: "r".into(),
            root_run_id: "r".into(),
            depth: 0,
            parent_run_id: None,
            subagent_id: None,
        };
        assert!(o.validate().is_ok());
        assert!(o.belongs_to_root("r"));
    }

    #[test]
    fn terminal_set() {
        assert!(is_terminal_verification_state(VerificationState::Released));
        assert!(!is_terminal_verification_state(VerificationState::Executing));
    }

    #[test]
    fn transition_table() {
        assert!(assert_verification_transition(
            VerificationState::NotRequested,
            VerificationState::Executing
        )
        .is_ok());
        assert!(assert_verification_transition(
            VerificationState::Released,
            VerificationState::Executing
        )
        .is_err());
        assert!(assert_verification_transition(
            VerificationState::Released,
            VerificationState::Released
        )
        .is_ok());
    }
}
