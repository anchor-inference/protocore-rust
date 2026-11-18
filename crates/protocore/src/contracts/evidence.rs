// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/evidence.py @ 5e0f073.
//!
//! Evidence a run observed, and the optional lifecycle that seals a
//! candidate answer and judges it. The reference freezes JSON metadata into
//! read-only mappings; a Rust value owned by a frozen model is immutable
//! already, so `freeze_json` / `thaw_json` have no counterpart and
//! [`canonical_json_object`] keeps only what the round trip changes: the
//! keys come out sorted.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::contracts::types::{
    BlockVisibility, ContractModel, ImageRefBlock, TextBlock, Timestamp, lax, str_enum,
};
use crate::json_utils::{DumpOptions, dumps_serde};

str_enum!(
    /// How a candidate is intended to be delivered to its reader.
    DeliveryMode {
        /// The candidate's content is delivered in the answer itself.
        Inline = "inline",
        /// The candidate is delivered as stored artifacts.
        Artifact = "artifact",
        /// The content in the answer and the artifacts beside it.
        Both = "both",
    }
);

str_enum!(
    /// Visibility policy for candidate content while checks execute.
    VerificationDelivery {
        /// The candidate is shown at once; verification runs behind it.
        Optimistic = "optimistic",
        /// The candidate is held until verification releases it.
        Gated = "gated",
    }
);

str_enum!(
    /// Outcome of one verification check.
    VerificationCheckStatus {
        /// The check passed.
        Passed = "pass",
        /// The check found the candidate wanting.
        Failed = "fail",
        /// The check could not run to a verdict.
        Error = "error",
        /// The check did not apply.
        Skipped = "skip",
    }
);

str_enum!(
    /// Ordered impact label supplied by a check implementation.
    VerificationSeverity {
        /// Informational; nothing to fix.
        Info = "info",
        /// A minor defect.
        Low = "low",
        /// A defect worth a repair.
        Medium = "medium",
        /// A defect that should block release.
        High = "high",
        /// A defect that must block release.
        Critical = "critical",
    }
);

str_enum!(
    /// The policy outcome recorded after verification.
    ReleaseDecision {
        /// The candidate is released.
        Release = "release",
        /// The candidate is released with a warning.
        Warn = "warn",
        /// The candidate is withheld.
        Block = "block",
    }
);

str_enum!(
    /// Durable phase of an optional verification lifecycle.
    VerificationState {
        /// The run asked for no verification.
        NotRequested = "not_requested",
        /// The run is still producing its candidate.
        Executing = "executing",
        /// A candidate is sealed and waits for verification.
        CandidateReady = "candidate_ready",
        /// The checks are running.
        Verifying = "verifying",
        /// A repair turn was asked for after a failed check.
        RepairRequested = "repair_requested",
        /// The run waits for the host to pick the verdict up.
        Pickup = "pickup",
        /// The candidate was released.
        Released = "released",
        /// The candidate was released with a warning.
        Warned = "warned",
        /// The candidate was withheld.
        Blocked = "blocked",
        /// Verification failed to reach a verdict.
        Failed = "failed",
        /// Verification was cancelled.
        Cancelled = "cancelled",
        /// The repair budget ran out before a release.
        BudgetExhausted = "budget_exhausted",
    }
);

impl VerificationState {
    /// The states this one may move to (`_VERIFICATION_TRANSITIONS`).
    pub fn successors(self) -> &'static [VerificationState] {
        use VerificationState as S;
        match self {
            S::NotRequested => &[S::Executing, S::Cancelled],
            S::Executing => &[
                S::CandidateReady,
                S::Pickup,
                S::Failed,
                S::Cancelled,
                S::BudgetExhausted,
            ],
            S::CandidateReady => &[
                S::Verifying,
                S::Released,
                S::Warned,
                S::Blocked,
                S::Pickup,
                S::Failed,
                S::Cancelled,
            ],
            S::Verifying => &[
                S::RepairRequested,
                S::Released,
                S::Warned,
                S::Blocked,
                S::Pickup,
                S::Failed,
                S::Cancelled,
                S::BudgetExhausted,
            ],
            S::RepairRequested => &[
                S::Executing,
                S::Pickup,
                S::Failed,
                S::Cancelled,
                S::BudgetExhausted,
            ],
            S::Pickup => &[
                S::Executing,
                S::CandidateReady,
                S::Verifying,
                S::RepairRequested,
                S::Failed,
                S::Cancelled,
                S::BudgetExhausted,
            ],
            S::Released
            | S::Warned
            | S::Blocked
            | S::Failed
            | S::Cancelled
            | S::BudgetExhausted => &[],
        }
    }
}

/// A verification phase change the transition table does not allow.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct InvalidVerificationTransitionError {
    /// The phase the verification was in.
    pub from_state: VerificationState,
    /// The phase the change asked for.
    pub to_state: VerificationState,
}

impl std::fmt::Display for InvalidVerificationTransitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid VerificationState transition: {} → {}",
            self.from_state, self.to_state
        )
    }
}

impl std::error::Error for InvalidVerificationTransitionError {}

/// Refuse a durable verification phase change that is not legal; staying put is.
pub fn assert_verification_transition(
    from_state: VerificationState,
    to_state: VerificationState,
) -> Result<(), InvalidVerificationTransitionError> {
    if to_state == from_state || from_state.successors().contains(&to_state) {
        Ok(())
    } else {
        Err(InvalidVerificationTransitionError {
            from_state,
            to_state,
        })
    }
}

/// Refuse a blank or padded opaque identifier.
pub fn require_nonempty_identifier(value: &str, field_name: &str) -> Result<(), String> {
    if value.is_empty() || value.trim() != value {
        return Err(format!("{field_name} must not be empty or padded"));
    }
    Ok(())
}

/// A JSON value with every object's keys sorted, recursively: what the
/// reference's `json.loads(json.dumps(value, sort_keys=True))` gives back.
pub fn sorted_json(value: &Value) -> Value {
    crate::exec::stack::deep(|| match value {
        Value::Object(map) => Value::Object(canonical_json_object(map)),
        Value::Array(items) => Value::Array(items.iter().map(sorted_json).collect()),
        other => other.clone(),
    })
}

/// `canonical_frozen_object` of a JSON object: its keys sorted, recursively.
pub fn canonical_json_object(value: &Map<String, Value>) -> Map<String, Value> {
    crate::exec::stack::deep(|| {
        let mut keys: Vec<&String> = value.keys().collect();
        keys.sort();
        keys.into_iter()
            .map(|key| (key.clone(), sorted_json(&value[key])))
            .collect()
    })
}

fn canonical_object_field<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Map<String, Value>, D::Error> {
    Ok(canonical_json_object(&Map::deserialize(deserializer)?))
}

fn require_non_negative(value: i64, field: &str) -> Result<(), String> {
    if value < 0 {
        return Err(format!(
            "{field}: Input should be greater than or equal to 0"
        ));
    }
    Ok(())
}

/// Frozen, caller-supplied requirements attached to a candidate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RequirementsManifest {
    /// The revision of the requirements, compared when a candidate is verified again.
    pub revision: String,
    /// The requirements themselves, as the caller wrote them.
    #[serde(default, deserialize_with = "canonical_object_field")]
    pub requirements: Map<String, Value>,
}

impl ContractModel for RequirementsManifest {}

/// Stable identity and integrity data for one candidate artifact.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ArtifactDeclaration {
    /// The artifact's id within the candidate.
    pub artifact_id: String,
    /// Where the artifact is stored.
    pub reference: String,
    /// Its media type.
    pub media_type: String,
    /// Its size in bytes.
    #[serde(deserialize_with = "lax::int")]
    pub size_bytes: i64,
    /// The digest of its content.
    pub digest: String,
}

impl ContractModel for ArtifactDeclaration {
    fn validate(&self) -> Result<(), String> {
        require_non_negative(self.size_bytes, "size_bytes")
    }
}

/// A claim's relation to a cited evidence record.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CitationSpan {
    /// The claim in the candidate's text.
    pub claim_id: String,
    /// The evidence record the claim cites.
    pub evidence_record_id: String,
    /// Where the claim starts in the candidate's text.
    #[serde(deserialize_with = "lax::int")]
    pub start_offset: i64,
    /// Where it ends.
    #[serde(deserialize_with = "lax::int")]
    pub end_offset: i64,
}

impl ContractModel for CitationSpan {
    fn validate(&self) -> Result<(), String> {
        require_non_negative(self.start_offset, "start_offset")?;
        require_non_negative(self.end_offset, "end_offset")?;
        if self.end_offset < self.start_offset {
            return Err("citation span end_offset must not precede start_offset".into());
        }
        Ok(())
    }
}

/// The run-tree location at which evidence was observed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RunTreeOrigin {
    /// The run that observed the evidence.
    pub run_id: String,
    /// The root run of its tree.
    pub root_run_id: String,
    /// How far below the root run it is (0 for the root).
    #[serde(deserialize_with = "lax::int")]
    pub depth: i64,
    /// The run that started it, for a child run.
    #[serde(default)]
    pub parent_run_id: Option<String>,
    /// The subagent the run belongs to, for a child run.
    #[serde(default)]
    pub subagent_id: Option<String>,
}

fn is_clean_identifier(value: &str) -> bool {
    !value.is_empty() && value.trim() == value
}

impl RunTreeOrigin {
    /// Whether this origin belongs to the durable root run `run_id`.
    pub fn belongs_to_root(&self, run_id: &str) -> bool {
        self.root_run_id == run_id
    }
}

impl ContractModel for RunTreeOrigin {
    fn validate(&self) -> Result<(), String> {
        if !is_clean_identifier(&self.run_id) {
            return Err("evidence origin run_id must be a non-padded, non-empty identifier".into());
        }
        if !is_clean_identifier(&self.root_run_id) {
            return Err(
                "evidence origin root_run_id must be a non-padded, non-empty identifier".into(),
            );
        }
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
        } else if !self
            .parent_run_id
            .as_deref()
            .is_some_and(is_clean_identifier)
            || !self.subagent_id.as_deref().is_some_and(is_clean_identifier)
        {
            return Err("descendant evidence origin must declare non-padded, non-empty immediate parent and subagent_id"
                .into());
        } else if self.parent_run_id.as_deref() == Some(self.run_id.as_str()) {
            return Err(
                "descendant evidence origin must not declare itself as immediate parent".into(),
            );
        } else if self.depth == 0 {
            return Err("descendant evidence origin must declare a depth below the root".into());
        }
        Ok(())
    }
}

/// One runtime-authored observation from a trusted producer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EvidenceRecord {
    /// The record's id within the ledger.
    pub record_id: String,
    /// Where in the run tree it was observed.
    pub origin: RunTreeOrigin,
    /// The trusted producer that wrote it.
    pub producer_id: String,
    /// The revision of that producer.
    pub producer_revision: String,
    /// The id of the thing observed.
    pub subject_id: String,
    /// Where the thing observed is.
    pub subject_reference: String,
    /// The digest of the observation.
    pub digest: String,
    /// When it was observed.
    #[serde(default = "Timestamp::now_utc")]
    pub observed_at: Timestamp,
    /// Canonical: keys sorted, recursively.
    #[serde(default, deserialize_with = "canonical_object_field")]
    pub metadata: Map<String, Value>,
}

impl ContractModel for EvidenceRecord {
    fn validate(&self) -> Result<(), String> {
        self.origin.validate()
    }
}

/// Trusted producer identity attached to one registered tool revision.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EvidenceProducerBinding {
    /// The producer's id.
    pub producer_id: String,
    /// The producer's revision.
    pub producer_revision: String,
}

impl ContractModel for EvidenceProducerBinding {
    fn validate(&self) -> Result<(), String> {
        require_nonempty_identifier(&self.producer_id, "producer_id")?;
        require_nonempty_identifier(&self.producer_revision, "producer_revision")
    }
}

/// What one tool invocation may say about the evidence it produces.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ToolEvidenceContext {
    /// Trusted immutable run-tree identity for evidence produced here.
    #[serde(default)]
    pub origin: Option<RunTreeOrigin>,
    /// Registered producer binding for this execution.
    #[serde(default)]
    pub producer_binding: Option<EvidenceProducerBinding>,
    /// Whether a parallel replay owns ordered admission for this invocation.
    #[serde(default, deserialize_with = "lax::boolean")]
    pub admission_deferred: bool,
}

impl ToolEvidenceContext {
    /// A copy naming the producer the dispatcher resolved.
    pub fn with_producer_binding(&self, binding: Option<EvidenceProducerBinding>) -> Self {
        Self {
            producer_binding: binding,
            ..self.clone()
        }
    }
}

impl ContractModel for ToolEvidenceContext {
    fn validate(&self) -> Result<(), String> {
        if let Some(origin) = &self.origin {
            origin.validate()?;
        }
        if let Some(binding) = &self.producer_binding {
            binding.validate()?;
        }
        Ok(())
    }
}

/// Evidence a ledger opened on top of, vouched for by orchestration.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct InheritedEvidencePrefix {
    /// The ledger the prefix was taken from.
    pub source_id: String,
    /// The ids of the records it carries, in order.
    pub record_ids: Vec<String>,
    /// The digest of those records.
    pub digest: String,
}

impl ContractModel for InheritedEvidencePrefix {
    fn validate(&self) -> Result<(), String> {
        require_nonempty_identifier(&self.source_id, "source_id")?;
        require_nonempty_identifier(&self.digest, "digest")?;
        if self.record_ids.is_empty() {
            return Err("inherited evidence prefix must reference at least one record".into());
        }
        for record_id in &self.record_ids {
            require_nonempty_identifier(record_id, "inherited evidence record_ids")?;
        }
        let unique: HashSet<&String> = self.record_ids.iter().collect();
        if unique.len() != self.record_ids.len() {
            return Err("inherited evidence prefix contains duplicate record ids".into());
        }
        Ok(())
    }
}

/// Append-only trusted evidence retained independently of model history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EvidenceLedger {
    /// The ledger's id.
    pub ledger_id: String,
    /// An open ledger belongs to the exact engine attempt that created it.  The binding is
    /// independent of its records so a ledger cannot be moved to a sibling before the first
    /// observation is appended.
    pub attempt_owner: RunTreeOrigin,
    /// The records, in the order they were appended.
    #[serde(default)]
    pub records: Vec<EvidenceRecord>,
    /// Evidence this ledger opened on top of rather than observed.  Its records were produced
    /// outside this run tree, so they cannot enter `records` without breaking the owner binding
    /// above; carrying them by reference keeps the binding exact and still lets a candidate cite
    /// them.
    #[serde(default)]
    pub inherited: Option<InheritedEvidencePrefix>,
}

impl EvidenceLedger {
    /// A stable digest over the ordered evidence records: SHA-256 of the
    /// sorted, compact, UTF-8 JSON dump (without `inherited` when absent).
    pub fn digest(&self) -> String {
        let mut content = match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        };
        if self.inherited.is_none() {
            content.shift_remove("inherited");
        }
        let payload = dumps_serde(
            &Value::Object(content),
            DumpOptions::compact().sorted().utf8(),
        );
        let digest = Sha256::digest(payload.as_bytes());
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// A new ledger with `record` appended exactly once.
    pub fn append(&self, record: EvidenceRecord) -> Result<Self, String> {
        if self
            .records
            .iter()
            .any(|existing| existing.record_id == record.record_id)
        {
            return Err(format!(
                "evidence record already exists: {}",
                record.record_id
            ));
        }
        if !record
            .origin
            .belongs_to_root(&self.attempt_owner.root_run_id)
        {
            return Err("evidence record origin is outside the attempt owner's run tree".into());
        }
        let conflicts = std::iter::once(&self.attempt_owner)
            .chain(self.records.iter().map(|existing| &existing.origin))
            .any(|known| known.run_id == record.origin.run_id && *known != record.origin);
        if conflicts {
            return Err(
                "evidence record origin conflicts with a recorded origin for the same run".into(),
            );
        }
        if self
            .inherited
            .as_ref()
            .is_some_and(|inherited| inherited.record_ids.contains(&record.record_id))
        {
            return Err(format!(
                "evidence record already exists: {}",
                record.record_id
            ));
        }
        let mut next = self.clone();
        next.records.push(record);
        Ok(next)
    }

    fn known_record_ids(&self) -> HashSet<&str> {
        let mut ids: HashSet<&str> = self
            .records
            .iter()
            .map(|record| record.record_id.as_str())
            .collect();
        if let Some(inherited) = &self.inherited {
            ids.extend(inherited.record_ids.iter().map(String::as_str));
        }
        ids
    }
}

impl ContractModel for EvidenceLedger {
    fn validate(&self) -> Result<(), String> {
        self.attempt_owner.validate()?;
        self.records.iter().try_for_each(ContractModel::validate)?;
        if let Some(inherited) = &self.inherited {
            inherited.validate()?;
        }
        let ids: Vec<&str> = self
            .records
            .iter()
            .map(|record| record.record_id.as_str())
            .collect();
        let unique: HashSet<&str> = ids.iter().copied().collect();
        if unique.len() != ids.len() {
            return Err("evidence ledger contains duplicate record ids".into());
        }
        if self.records.iter().any(|record| {
            !record
                .origin
                .belongs_to_root(&self.attempt_owner.root_run_id)
        }) {
            return Err("evidence ledger records are outside the attempt owner's run tree".into());
        }
        let mut positions: indexmap::IndexMap<&str, &RunTreeOrigin> = indexmap::IndexMap::new();
        positions.insert(&self.attempt_owner.run_id, &self.attempt_owner);
        for record in &self.records {
            let known = *positions
                .entry(record.origin.run_id.as_str())
                .or_insert(&record.origin);
            if *known != record.origin {
                return Err("evidence ledger states conflicting origins for one run".into());
            }
        }
        if self.inherited.as_ref().is_some_and(|inherited| {
            inherited
                .record_ids
                .iter()
                .any(|record_id| unique.contains(record_id.as_str()))
        }) {
            return Err("inherited evidence prefix overlaps this ledger's own records".into());
        }
        Ok(())
    }
}

/// Integrity-pinned reference to the evidence ledger a candidate used.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EvidenceLedgerReference {
    /// The ledger's id.
    pub ledger_id: String,
    /// The ledger's digest when the candidate used it.
    pub digest: String,
}

impl ContractModel for EvidenceLedgerReference {}

/// A reader-facing block of a candidate: text or an image reference
/// (`TextBlock | ImageRefBlock`, a smart union).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum CandidateBlock {
    /// A text block.
    Text(TextBlock),
    /// A reference to a stored image.
    ImageRef(ImageRefBlock),
}

impl<'de> Deserialize<'de> for CandidateBlock {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let value = Value::deserialize(deserializer)?;
        let text = TextBlock::from_json(value.clone());
        let image = ImageRefBlock::from_json(value.clone());
        let set = |fields: &[&str]| {
            fields
                .iter()
                .filter(|field| value.get(**field).is_some())
                .count()
        };
        match (text, image) {
            (Ok(text), Ok(image)) => {
                if set(&["kind", "blob_ref", "mime_type"]) > set(&["kind", "text", "visibility"]) {
                    Ok(Self::ImageRef(image))
                } else {
                    Ok(Self::Text(text))
                }
            }
            (Ok(text), Err(_)) => Ok(Self::Text(text)),
            (Err(_), Ok(image)) => Ok(Self::ImageRef(image)),
            (Err(text), Err(image)) => Err(D::Error::custom(format!("{text}; {image}"))),
        }
    }
}

fn reader_visible(blocks: &[CandidateBlock]) -> bool {
    !blocks.iter().any(|block| {
        matches!(block, CandidateBlock::Text(text)
            if matches!(text.visibility, BlockVisibility::Hidden | BlockVisibility::Debug))
    })
}

/// Sealed candidate output and declarations supplied to verification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CandidateBundle {
    /// The candidate's id.
    pub candidate_id: String,
    /// The run that produced it.
    pub run_id: String,
    /// Which generation attempt of the run produced it (1 for the first).
    #[serde(deserialize_with = "lax::int")]
    pub generation_attempt: i64,
    /// Where the candidate's content is stored, when it is not inline.
    #[serde(default)]
    pub content_reference: Option<String>,
    /// Candidates contain only reader-facing blocks with scalar immutable fields. Operational tool
    /// blocks retain mutable metadata by contract and belong to run history, not to a sealed
    /// deliverable.
    #[serde(default)]
    pub content_blocks: Vec<CandidateBlock>,
    /// The artifacts the candidate declares.
    #[serde(default)]
    pub artifacts: Vec<ArtifactDeclaration>,
    /// The requirements it is verified against.
    pub requirements: RequirementsManifest,
    /// The evidence ledger it used.
    pub evidence_ledger: EvidenceLedgerReference,
    /// The citations of its claims.
    #[serde(default)]
    pub citations: Vec<CitationSpan>,
    /// How it is delivered to the reader.
    pub delivery_mode: DeliveryMode,
    /// A set in the reference: serialised in the order the set iterates,
    /// which Python does not fix; kept here sorted and without duplicates.
    #[serde(default, deserialize_with = "sorted_unique_strings")]
    pub reader_capabilities: Vec<String>,
}

fn sorted_unique_strings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let mut items = Vec::<String>::deserialize(deserializer)?;
    items.sort();
    items.dedup();
    Ok(items)
}

impl ContractModel for CandidateBundle {
    fn validate(&self) -> Result<(), String> {
        require_non_negative(self.generation_attempt, "generation_attempt")?;
        self.artifacts
            .iter()
            .try_for_each(ContractModel::validate)?;
        self.citations
            .iter()
            .try_for_each(ContractModel::validate)?;
        if self.content_reference.as_deref().unwrap_or("").is_empty()
            && self.content_blocks.is_empty()
            && self.artifacts.is_empty()
        {
            return Err("candidate must declare content or an artifact".into());
        }
        if !reader_visible(&self.content_blocks) {
            return Err("candidate must not contain non-reader-visible text blocks".into());
        }
        Ok(())
    }
}

/// A machine-readable observation reported by one check.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VerificationFinding {
    /// A machine-readable code of the finding.
    pub code: String,
    /// How serious it is.
    pub severity: VerificationSeverity,
    /// The evidence records the finding rests on.
    #[serde(default)]
    pub evidence_record_ids: Vec<String>,
    /// The citations the finding is about.
    #[serde(default)]
    pub citation_spans: Vec<CitationSpan>,
    /// What a repair turn should change, when the check can say.
    #[serde(default)]
    pub repair_hint: Option<String>,
}

impl ContractModel for VerificationFinding {
    fn validate(&self) -> Result<(), String> {
        self.citation_spans
            .iter()
            .try_for_each(ContractModel::validate)
    }
}

/// Measured resource use of a check invocation.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VerificationResourceUse {
    /// Model tokens the check spent.
    #[serde(deserialize_with = "lax::int")]
    pub tokens: i64,
    /// How long the check ran, in milliseconds.
    #[serde(deserialize_with = "lax::int")]
    pub duration_ms: i64,
    /// What the check cost, in millionths of the currency unit.
    #[serde(deserialize_with = "lax::int")]
    pub cost_microunits: i64,
}

impl ContractModel for VerificationResourceUse {
    fn validate(&self) -> Result<(), String> {
        require_non_negative(self.tokens, "tokens")?;
        require_non_negative(self.duration_ms, "duration_ms")?;
        require_non_negative(self.cost_microunits, "cost_microunits")
    }
}

/// The typed outcome of one exact check revision.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VerificationCheckResult {
    /// The check's id.
    pub check_id: String,
    /// The check's revision.
    pub revision: String,
    /// Whether it passed, failed or could not decide.
    pub status: VerificationCheckStatus,
    /// How serious its outcome is.
    pub severity: VerificationSeverity,
    /// What it found.
    #[serde(default)]
    pub findings: Vec<VerificationFinding>,
    /// A strict bool: only `true` / `false`.
    pub deterministic: bool,
    /// A strict bool: only `true` / `false`.
    pub idempotent: bool,
    /// What it spent.
    pub resource_use: VerificationResourceUse,
}

impl ContractModel for VerificationCheckResult {
    fn validate(&self) -> Result<(), String> {
        self.findings.iter().try_for_each(ContractModel::validate)?;
        self.resource_use.validate()
    }
}

/// The aggregate machine decision for a candidate verification attempt.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct VerificationReport {
    /// The report's id.
    pub report_id: String,
    /// The candidate verified.
    pub candidate_id: String,
    /// The verification profile used.
    pub profile_id: String,
    /// The profile's revision.
    pub profile_revision: String,
    /// The result of each check.
    pub results: Vec<VerificationCheckResult>,
    /// Whether the candidate may be released.
    pub decision: ReleaseDecision,
}

impl ContractModel for VerificationReport {
    fn validate(&self) -> Result<(), String> {
        self.results.iter().try_for_each(ContractModel::validate)
    }
}

/// One atomic reader-facing projection of an approved sealed candidate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CandidateReleasedProjection {
    /// The candidate released.
    pub candidate_id: String,
    /// The report that approved it.
    pub report_id: String,
    /// The decision of that report.
    pub decision: ReleaseDecision,
    /// Where the content is stored, when it is not inline.
    #[serde(default)]
    pub content_reference: Option<String>,
    /// The content the reader sees.
    #[serde(default)]
    pub content_blocks: Vec<CandidateBlock>,
    /// The artifacts released with it.
    #[serde(default)]
    pub artifacts: Vec<ArtifactDeclaration>,
    /// The citations of its claims.
    #[serde(default)]
    pub citations: Vec<CitationSpan>,
    /// The evidence ledger it used.
    pub evidence_ledger: EvidenceLedgerReference,
    /// How it is delivered to the reader.
    pub delivery_mode: DeliveryMode,
}

impl CandidateReleasedProjection {
    /// Build a projection only from a terminal release/warn lifecycle.
    pub fn from_lifecycle(lifecycle: &VerificationLifecycle) -> Result<Self, String> {
        if !matches!(
            lifecycle.state,
            VerificationState::Released | VerificationState::Warned
        ) {
            return Err(
                "candidate release projection requires a released or warned lifecycle".into(),
            );
        }
        let (Some(candidate), Some(report)) = (&lifecycle.candidate, &lifecycle.report) else {
            return Err("candidate release projection requires candidate and report".into());
        };
        let projection = Self {
            candidate_id: candidate.candidate_id.clone(),
            report_id: report.report_id.clone(),
            decision: report.decision,
            content_reference: candidate.content_reference.clone(),
            content_blocks: candidate.content_blocks.clone(),
            artifacts: candidate.artifacts.clone(),
            citations: candidate.citations.clone(),
            evidence_ledger: candidate.evidence_ledger.clone(),
            delivery_mode: candidate.delivery_mode,
        };
        projection.validate()?;
        Ok(projection)
    }

    /// The stable JSON payload of a reader-facing projection (`None`s left out).
    pub fn event_payload(&self) -> Map<String, Value> {
        match exclude_none(&self.to_json()) {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

impl ContractModel for CandidateReleasedProjection {
    fn validate(&self) -> Result<(), String> {
        self.artifacts
            .iter()
            .try_for_each(ContractModel::validate)?;
        self.citations
            .iter()
            .try_for_each(ContractModel::validate)?;
        if !matches!(
            self.decision,
            ReleaseDecision::Release | ReleaseDecision::Warn
        ) {
            return Err("candidate release projection requires a release or warn decision".into());
        }
        if !reader_visible(&self.content_blocks) {
            return Err(
                "candidate release projection must not contain non-reader-visible text blocks"
                    .into(),
            );
        }
        Ok(())
    }
}

/// A model dump with `exclude_none=True`: every `null` field of every
/// object left out (list items are kept).
pub fn exclude_none(value: &Value) -> Value {
    crate::exec::stack::deep(|| match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(_, item)| !item.is_null())
                .map(|(key, item)| (key.clone(), exclude_none(item)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(exclude_none).collect()),
        other => other.clone(),
    })
}

/// The single typed snapshot payload of the optional verification runtime state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationLifecycle {
    /// The phase the verification is in.
    #[serde(default = "not_requested")]
    pub state: VerificationState,
    /// The evidence ledger, once one is open.
    #[serde(default)]
    pub ledger: Option<EvidenceLedger>,
    /// The sealed candidate, once there is one.
    #[serde(default)]
    pub candidate: Option<CandidateBundle>,
    /// The latest verification report.
    #[serde(default)]
    pub report: Option<VerificationReport>,
    /// How many repair cycles ran.
    #[serde(default, deserialize_with = "lax::int")]
    pub repair_cycles: i64,
    /// Why the state could not be restored from a snapshot, when it could not.
    #[serde(default)]
    pub restore_error: Option<String>,
}

fn not_requested() -> VerificationState {
    VerificationState::NotRequested
}

impl Default for VerificationLifecycle {
    fn default() -> Self {
        Self {
            state: VerificationState::NotRequested,
            ledger: None,
            candidate: None,
            report: None,
            repair_cycles: 0,
            restore_error: None,
        }
    }
}

fn require_known_ids<'a>(
    referenced: impl Iterator<Item = &'a String>,
    known: &HashSet<&str>,
    context: &str,
) -> Result<(), String> {
    let mut referenced = referenced;
    if referenced.any(|id| !known.contains(id.as_str())) {
        return Err(format!("{context} references unknown evidence record ids"));
    }
    Ok(())
}

impl VerificationLifecycle {
    /// The next legal lifecycle state, the prior one untouched.
    pub fn transition_to(&self, state: VerificationState) -> Result<Self, String> {
        use VerificationState as S;
        assert_verification_transition(self.state, state).map_err(|error| error.to_string())?;
        let mut next = self.clone();
        next.state = state;
        if state == S::Executing && (self.state == S::RepairRequested || self.candidate.is_some()) {
            next.ledger = None;
            next.candidate = None;
        }
        if matches!(
            state,
            S::NotRequested
                | S::Executing
                | S::CandidateReady
                | S::Verifying
                | S::Pickup
                | S::Failed
                | S::Cancelled
                | S::BudgetExhausted
        ) {
            next.report = None;
        }
        next.validate()?;
        Ok(next)
    }

    /// Attach `report` and enter its matching terminal state, atomically.
    pub fn terminalize(&self, report: VerificationReport) -> Result<Self, String> {
        let terminal = match report.decision {
            ReleaseDecision::Release => VerificationState::Released,
            ReleaseDecision::Warn => VerificationState::Warned,
            ReleaseDecision::Block => VerificationState::Blocked,
        };
        assert_verification_transition(self.state, terminal).map_err(|error| error.to_string())?;
        let mut next = self.clone();
        next.state = terminal;
        next.report = Some(report);
        next.validate()?;
        Ok(next)
    }

    /// Deterministic JSON state for a run snapshot (`None`s left out).
    pub fn snapshot(&self) -> Map<String, Value> {
        match exclude_none(&self.to_json()) {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    /// Restore typed state; malformed durable data fails closed.
    pub fn from_snapshot(value: &Value) -> Self {
        let failed = |reason: &str| Self {
            state: VerificationState::Failed,
            restore_error: Some(reason.to_owned()),
            ..Self::default()
        };
        let Value::Object(map) = value else {
            return failed("verification snapshot is not an object");
        };
        if !map.contains_key("state") {
            return failed("verification snapshot is missing state");
        }
        Self::from_json(value.clone())
            .unwrap_or_else(|_| failed("verification snapshot failed validation"))
    }
}

impl ContractModel for VerificationLifecycle {
    fn validate(&self) -> Result<(), String> {
        use VerificationState as S;
        if let Some(ledger) = &self.ledger {
            ledger.validate()?;
        }
        if let Some(candidate) = &self.candidate {
            candidate.validate()?;
        }
        if let Some(report) = &self.report {
            report.validate()?;
        }
        require_non_negative(self.repair_cycles, "repair_cycles")?;
        let state = self.state;
        if self.candidate.is_some() && self.ledger.is_none() {
            return Err("lifecycle candidate and ledger must be present together".into());
        }
        if self.candidate.is_none()
            && self.ledger.is_some()
            && !matches!(state, S::Executing | S::Pickup)
        {
            return Err(
                "an unsealed evidence ledger is valid only while executing or in pickup".into(),
            );
        }
        if self.candidate.is_some() && state == S::Executing {
            return Err("executing lifecycle must not contain a sealed candidate".into());
        }
        let candidate_required = matches!(
            state,
            S::CandidateReady
                | S::Verifying
                | S::RepairRequested
                | S::Released
                | S::Warned
                | S::Blocked
        );
        if candidate_required && self.candidate.is_none() {
            return Err(format!(
                "lifecycle state {state} requires candidate and ledger"
            ));
        }
        let report_required = matches!(
            state,
            S::RepairRequested | S::Released | S::Warned | S::Blocked
        );
        if report_required && self.report.is_none() {
            return Err(format!("lifecycle state {state} requires a report"));
        }
        if !report_required && self.report.is_some() {
            return Err(format!("lifecycle state {state} forbids a report"));
        }
        let mut known: HashSet<&str> = HashSet::new();
        if let (Some(candidate), Some(ledger)) = (&self.candidate, &self.ledger) {
            let reference = &candidate.evidence_ledger;
            if reference.ledger_id != ledger.ledger_id || reference.digest != ledger.digest() {
                return Err(
                    "candidate evidence ledger reference does not match lifecycle ledger".into(),
                );
            }
            known = ledger.known_record_ids();
            require_known_ids(
                candidate
                    .citations
                    .iter()
                    .map(|span| &span.evidence_record_id),
                &known,
                "candidate citation",
            )?;
        }
        if let Some(report) = &self.report {
            let Some(candidate) = &self.candidate else {
                return Err("verification report requires a candidate".into());
            };
            if report.candidate_id != candidate.candidate_id {
                return Err(
                    "verification report candidate does not match lifecycle candidate".into(),
                );
            }
            let findings = || {
                report
                    .results
                    .iter()
                    .flat_map(|result| result.findings.iter())
            };
            require_known_ids(
                findings().flat_map(|finding| finding.evidence_record_ids.iter()),
                &known,
                "verification finding evidence",
            )?;
            require_known_ids(
                findings().flat_map(|finding| {
                    finding
                        .citation_spans
                        .iter()
                        .map(|span| &span.evidence_record_id)
                }),
                &known,
                "verification finding citation",
            )?;
            let required = match state {
                S::Released => Some(ReleaseDecision::Release),
                S::Warned => Some(ReleaseDecision::Warn),
                S::Blocked => Some(ReleaseDecision::Block),
                _ => None,
            };
            if let Some(required) = required
                && report.decision != required
            {
                return Err(format!(
                    "lifecycle state {state} requires {required} decision"
                ));
            }
        }
        if self.restore_error.is_some() && state != S::Failed {
            return Err("restore_error is valid only for a failed lifecycle".into());
        }
        Ok(())
    }
}
