// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Typed, domain-neutral contracts for candidate verification.
//!
//! The models here describe durable runtime facts. They intentionally do not
//! infer those facts from generated text: adapters and trusted tools create
//! evidence records, while higher layers choose profiles and perform checks.

use indexmap::IndexMap;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::contracts::types::{BlockVisibility, ImageRefBlock, TextBlock};

fn utc_now() -> DateTime<Utc> {
    crate::contracts::types::utc_now()
}

/// Render one float the way the reference encoding renders it.
///
/// Two implementations that disagree here disagree about every digest that
/// covers a number, so the shortest round-tripping digits are laid out under
/// the reference rule rather than this language's: fixed notation while the
/// decimal point sits within the window `(-4, 16]`, exponential outside it
/// with a sign and at least two exponent digits, and a trailing `.0` on a
/// value that would otherwise read as an integer.
fn canonical_float(value: f64) -> String {
    if !value.is_finite() {
        // A digest is taken over JSON, which has no spelling for these; the
        // encoder refuses the value before it can reach a fingerprint.
        return String::from("null");
    }
    let shortest = format!("{value:e}");
    let (mantissa, exponent) = match shortest.split_once('e') {
        Some(parts) => parts,
        None => return shortest,
    };
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let sign = if mantissa.starts_with('-') { "-" } else { "" };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    // Where the decimal point sits, counted from the left of the digits.
    let point = exponent + 1;

    if point <= -4 || point > 16 {
        let mut out = String::from(sign);
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let power = point - 1;
        let mark = if power < 0 { '-' } else { '+' };
        out.push_str(&format!("e{mark}{:02}", power.abs()));
        return out;
    }
    if point <= 0 {
        return format!("{sign}0.{}{digits}", "0".repeat(-point as usize));
    }
    let point = point as usize;
    if point >= digits.len() {
        return format!("{sign}{digits}{}.0", "0".repeat(point - digits.len()));
    }
    format!("{sign}{}.{}", &digits[..point], &digits[point..])
}

struct CanonicalFloats;

impl serde_json::ser::Formatter for CanonicalFloats {
    fn write_f32<W>(&mut self, writer: &mut W, value: f32) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        writer.write_all(canonical_float(value as f64).as_bytes())
    }

    fn write_f64<W>(&mut self, writer: &mut W, value: f64) -> std::io::Result<()>
    where
        W: ?Sized + std::io::Write,
    {
        writer.write_all(canonical_float(value).as_bytes())
    }
}

/// Rebuild a value with every object key in sorted order.
///
/// The fingerprint has to agree across processes that built the same content
/// in different orders, so the sort is done here rather than inherited from
/// whichever map type the value happens to carry.
fn key_sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut sorted = serde_json::Map::with_capacity(map.len());
            for key in keys {
                sorted.insert(key.clone(), key_sorted(&map[key]));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.iter().map(key_sorted).collect()),
        other => other.clone(),
    }
}

/// Encode a JSON-compatible value in the one form every reader fingerprints.
///
/// Compact separators, keys sorted, non-ASCII left as UTF-8, and floats laid
/// out by [`canonical_float`] — the byte sequence the reference implementation
/// produces with `sort_keys=True`, `separators=(",", ":")` and
/// `ensure_ascii=False`.
pub fn canonical_encoding(value: &Value) -> String {
    let mut buffer = Vec::new();
    let mut encoder = serde_json::Serializer::with_formatter(&mut buffer, CanonicalFloats);
    if key_sorted(value).serialize(&mut encoder).is_err() {
        return String::from("null");
    }
    String::from_utf8(buffer).unwrap_or_else(|_| String::from("null"))
}

/// Hash a JSON-compatible value using one stable cross-process encoding.
pub fn canonical_digest(value: &Value) -> String {
    sha256_hex(canonical_encoding(value).as_bytes())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Reject a blank opaque identifier without assigning it domain meaning.
pub fn require_identifier(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty() || value.trim() != value {
        return Err(format!("{field} must not be empty or padded"));
    }
    Ok(())
}

/// Accept an opaque identifier whose subject may have nothing to identify.
///
/// The empty string is the single spelling of "there is nothing here"; anything
/// else must be a well-formed identifier, so a padded or whitespace-only value
/// is malformed rather than a second way of writing absence.
pub fn allow_absent_identifier(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty() {
        return Ok(());
    }
    require_identifier(value, field)
}

fn require_non_negative(value: i64, field: &str) -> Result<(), String> {
    if value < 0 {
        return Err(format!("{field} must be greater than or equal to 0"));
    }
    Ok(())
}

/// Drop the null entries a `None` model field contributes, without descending
/// into caller-owned JSON objects, whose null values are content.
fn strip_none(value: &mut Value, opaque: &[&str]) {
    match value {
        Value::Object(map) => {
            map.retain(|_, item| !item.is_null());
            for (key, item) in map.iter_mut() {
                if !opaque.contains(&key.as_str()) {
                    strip_none(item, opaque);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                strip_none(item, opaque);
            }
        }
        _ => {}
    }
}

/// The free-form JSON fields these models carry on behalf of their callers.
const OPAQUE_JSON_FIELDS: [&str; 2] = ["metadata", "requirements"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    Inline,
    Artifact,
    Both,
}
impl DeliveryMode {
    pub const ALL: [Self; 3] = [Self::Inline, Self::Artifact, Self::Both];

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
    pub const ALL: [Self; 3] = [Self::Shadow, Self::Warn, Self::Enforce];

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
    pub const ALL: [Self; 2] = [Self::Optimistic, Self::Gated];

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
    pub const ALL: [Self; 4] = [Self::Passed, Self::Failed, Self::Error, Self::Skipped];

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
    pub const ALL: [Self; 5] = [
        Self::Info,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Critical,
    ];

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
    pub const ALL: [Self; 3] = [Self::Release, Self::Warn, Self::Block];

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

pub fn allowed_transitions(from: VerificationState) -> HashSet<VerificationState> {
    use VerificationState::*;
    match from {
        NotRequested => HashSet::from([Executing, Cancelled]),
        Executing => HashSet::from([CandidateReady, Pickup, Failed, Cancelled, BudgetExhausted]),
        CandidateReady => HashSet::from([
            Verifying, Released, Warned, Blocked, Pickup, Failed, Cancelled,
        ]),
        Verifying => HashSet::from([
            RepairRequested,
            Released,
            Warned,
            Blocked,
            Pickup,
            Failed,
            Cancelled,
            BudgetExhausted,
        ]),
        RepairRequested => HashSet::from([Executing, Pickup, Failed, Cancelled, BudgetExhausted]),
        Pickup => HashSet::from([
            Executing,
            CandidateReady,
            Verifying,
            RepairRequested,
            Failed,
            Cancelled,
            BudgetExhausted,
        ]),
        Released | Warned | Blocked | Failed | Cancelled | BudgetExhausted => HashSet::new(),
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("invalid VerificationState transition: {from} → {to}")]
pub struct InvalidVerificationTransitionError {
    pub from_state: VerificationState,
    pub to_state: VerificationState,
    from: String,
    to: String,
}

/// Raise if a durable verification phase change is not legal.
///
/// Reapplying the current phase is explicitly valid so a redelivered lifecycle
/// command is idempotent.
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
        from_state: from,
        to_state: to,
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
    pub requirements: IndexMap<String, Value>,
}

impl RequirementsManifest {
    pub fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactDeclaration {
    pub artifact_id: String,
    pub reference: String,
    pub media_type: String,
    pub size_bytes: i64,
    pub digest: String,
}

impl ArtifactDeclaration {
    pub fn validate(&self) -> Result<(), String> {
        require_non_negative(self.size_bytes, "size_bytes")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CitationSpan {
    pub claim_id: String,
    pub evidence_record_id: String,
    pub start_offset: i64,
    pub end_offset: i64,
}

impl CitationSpan {
    pub fn validate(&self) -> Result<(), String> {
        require_non_negative(self.start_offset, "start_offset")?;
        require_non_negative(self.end_offset, "end_offset")?;
        if self.end_offset < self.start_offset {
            return Err("citation span end_offset must not precede start_offset".into());
        }
        Ok(())
    }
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
        // Depth and the ids describe one position, so they are checked against
        // each other here. A depth that disagrees with the ids is the signature
        // of a second, independent account of where the run sat, and this field
        // exists precisely to be trusted once the tree is gone.
        if self.run_id == self.root_run_id {
            if self.parent_run_id.is_some() || self.subagent_id.is_some() {
                return Err("root evidence origin must not declare an immediate parent".into());
            }
            if self.depth != 0 {
                return Err("root evidence origin must declare depth 0".into());
            }
            return Ok(());
        }
        let well_formed = match (&self.parent_run_id, &self.subagent_id) {
            (Some(parent), Some(subagent)) => {
                !parent.is_empty()
                    && parent.trim() == parent
                    && !subagent.is_empty()
                    && subagent.trim() == subagent
            }
            _ => false,
        };
        if !well_formed {
            return Err(
                "descendant evidence origin must declare non-padded, non-empty immediate parent and subagent_id"
                    .into(),
            );
        }
        if self.parent_run_id.as_deref() == Some(self.run_id.as_str()) {
            return Err(
                "descendant evidence origin must not declare itself as immediate parent".into(),
            );
        }
        if self.depth == 0 {
            return Err("descendant evidence origin must declare a depth below the root".into());
        }
        Ok(())
    }

    /// Return whether this origin belongs to the given durable root run.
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
    pub metadata: IndexMap<String, Value>,
}

impl EvidenceRecord {
    pub fn validate(&self) -> Result<(), String> {
        self.origin.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceProducerBinding {
    pub producer_id: String,
    pub producer_revision: String,
}

impl EvidenceProducerBinding {
    pub fn validate(&self) -> Result<(), String> {
        require_identifier(&self.producer_id, "producer_id")?;
        require_identifier(&self.producer_revision, "producer_revision")?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InheritedEvidencePrefix {
    pub source_id: String,
    pub record_ids: Vec<String>,
    pub digest: String,
}

impl InheritedEvidencePrefix {
    pub fn validate(&self) -> Result<(), String> {
        require_identifier(&self.source_id, "source_id")?;
        require_identifier(&self.digest, "digest")?;
        if self.record_ids.is_empty() {
            return Err("inherited evidence prefix must reference at least one record".into());
        }
        for record_id in &self.record_ids {
            require_identifier(record_id, "inherited evidence record_ids")?;
        }
        let unique: HashSet<&String> = self.record_ids.iter().collect();
        if unique.len() != self.record_ids.len() {
            return Err("inherited evidence prefix contains duplicate record ids".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceLedger {
    pub ledger_id: String,
    /// An open ledger belongs to the exact engine attempt that created it. The
    /// binding is independent of its records so a ledger cannot be moved to a
    /// sibling before the first observation is appended.
    pub attempt_owner: RunTreeOrigin,
    #[serde(default)]
    pub records: Vec<EvidenceRecord>,
    /// Evidence this ledger opened on top of rather than observed.
    #[serde(default)]
    pub inherited: Option<InheritedEvidencePrefix>,
}

impl EvidenceLedger {
    pub fn validate(&self) -> Result<(), String> {
        self.attempt_owner.validate()?;
        for record in &self.records {
            record.validate()?;
        }
        let mut seen: HashSet<&str> = HashSet::new();
        for record in &self.records {
            if !seen.insert(record.record_id.as_str()) {
                return Err("evidence ledger contains duplicate record ids".into());
            }
        }
        // Membership in the owner's run tree, not equality with the owner: a
        // ledger holds what its own tree observed, including descendants.
        if self
            .records
            .iter()
            .any(|record| !record.origin.belongs_to_root(&self.attempt_owner.root_run_id))
        {
            return Err("evidence ledger records are outside the attempt owner's run tree".into());
        }
        // Tree membership compares the root and nothing else, so on its own it
        // would admit two records naming one run at two different positions. A
        // run occupies one position, and a sealed ledger that answers "who
        // produced this" two ways cannot be reconciled after the fact.
        let mut positions: HashMap<&str, &RunTreeOrigin> = HashMap::new();
        positions.insert(self.attempt_owner.run_id.as_str(), &self.attempt_owner);
        for record in &self.records {
            match positions.entry(record.origin.run_id.as_str()) {
                Entry::Occupied(existing) => {
                    if *existing.get() != &record.origin {
                        return Err("evidence ledger states conflicting origins for one run".into());
                    }
                }
                Entry::Vacant(slot) => {
                    slot.insert(&record.origin);
                }
            }
        }
        if let Some(inherited) = &self.inherited {
            inherited.validate()?;
            let own: HashSet<&str> = self
                .records
                .iter()
                .map(|record| record.record_id.as_str())
                .collect();
            if inherited
                .record_ids
                .iter()
                .any(|id| own.contains(id.as_str()))
            {
                return Err("inherited evidence prefix overlaps this ledger's own records".into());
            }
        }
        Ok(())
    }

    /// Return a stable digest over the ordered immutable evidence records.
    ///
    /// A ledger that opened on nothing digests over its own records alone: an
    /// absent component is not content. Serialising it as a null would tie the
    /// digest to the model's field list rather than to what the ledger holds,
    /// so introducing an optional facet would stop every reference already
    /// issued from matching content that never changed.
    pub fn digest(&self) -> String {
        let mut content = serde_json::to_value(self).unwrap_or(Value::Null);
        if self.inherited.is_none()
            && let Some(map) = content.as_object_mut()
        {
            map.remove("inherited");
        }
        canonical_digest(&content)
    }

    /// Return a new ledger with one record appended exactly once.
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
            return Err(
                "evidence record origin is outside the attempt owner's run tree".into(),
            );
        }
        // Appending copies the ledger rather than revalidating it, so the
        // one-position-per-run rule is checked by hand here exactly as the
        // duplicate-id rule above is.
        let conflicting = std::iter::once(&self.attempt_owner)
            .chain(self.records.iter().map(|existing| &existing.origin))
            .any(|known| known.run_id == record.origin.run_id && *known != record.origin);
        if conflicting {
            return Err(
                "evidence record origin conflicts with a recorded origin for the same run".into(),
            );
        }
        if let Some(inherited) = &self.inherited
            && inherited.record_ids.contains(&record.record_id)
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

    /// Every record id a citation may be answered against.
    fn answerable_record_ids(&self) -> HashSet<String> {
        let mut ids: HashSet<String> = self
            .records
            .iter()
            .map(|record| record.record_id.clone())
            .collect();
        if let Some(inherited) = &self.inherited {
            ids.extend(inherited.record_ids.iter().cloned());
        }
        ids
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceLedgerReference {
    pub ledger_id: String,
    pub digest: String,
}

impl EvidenceLedgerReference {
    pub fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateBundle {
    pub candidate_id: String,
    pub run_id: String,
    pub generation_attempt: i64,
    #[serde(default)]
    pub content_reference: Option<String>,
    /// Candidates contain only reader-facing blocks with scalar immutable
    /// fields. Operational tool blocks retain mutable metadata by contract and
    /// belong to run history, not to a sealed deliverable.
    #[serde(default)]
    pub content_blocks: Vec<CandidateContentBlock>,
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

/// One sealed reader-facing block: prose or an image reference, nothing else.
///
/// Operational tool blocks retain mutable metadata by contract and belong to
/// run history, so the candidate cannot hold one — the shape refuses it rather
/// than a check catching it afterwards.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum CandidateContentBlock {
    Text(TextBlock),
    ImageRef(ImageRefBlock),
}

impl<'de> Deserialize<'de> for CandidateContentBlock {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        // An omitted kind reads as prose, which is what the block declaration
        // itself defaults to.
        match value.get("kind").and_then(Value::as_str).unwrap_or("text") {
            "text" => TextBlock::deserialize(value)
                .map(Self::Text)
                .map_err(serde::de::Error::custom),
            "image_ref" => ImageRefBlock::deserialize(value)
                .map(Self::ImageRef)
                .map_err(serde::de::Error::custom),
            other => Err(serde::de::Error::custom(format!(
                "candidate content blocks must be reader-facing text or image references, got {other}"
            ))),
        }
    }
}

fn validate_reader_facing_blocks(
    blocks: &[CandidateContentBlock],
    context: &str,
) -> Result<(), String> {
    for block in blocks {
        if let CandidateContentBlock::Text(text) = block
            && matches!(
                text.visibility,
                BlockVisibility::Hidden | BlockVisibility::Debug
            )
        {
            return Err(format!(
                "{context} must not contain non-reader-visible text blocks"
            ));
        }
    }
    Ok(())
}

impl CandidateBundle {
    pub fn validate(&self) -> Result<(), String> {
        require_non_negative(self.generation_attempt, "generation_attempt")?;
        self.requirements.validate()?;
        for artifact in &self.artifacts {
            artifact.validate()?;
        }
        for citation in &self.citations {
            citation.validate()?;
        }
        if self.content_reference.as_deref().unwrap_or("").is_empty()
            && self.content_blocks.is_empty()
            && self.artifacts.is_empty()
        {
            return Err("candidate must declare content or an artifact".into());
        }
        validate_reader_facing_blocks(&self.content_blocks, "candidate")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationCheckSelector {
    pub check_id: String,
    pub revision: String,
    #[serde(default)]
    pub accepted_artifact_types: Vec<String>,
}

fn validate_accepted_artifact_types(values: &[String]) -> Result<(), String> {
    let unique: HashSet<&String> = values.iter().collect();
    if unique.len() != values.len() {
        return Err("accepted artifact types must be unique".into());
    }
    for artifact_type in values {
        require_identifier(artifact_type, "accepted_artifact_types")?;
    }
    Ok(())
}

impl VerificationCheckSelector {
    pub fn validate(&self) -> Result<(), String> {
        require_identifier(&self.check_id, "check_id")?;
        require_identifier(&self.revision, "revision")?;
        validate_accepted_artifact_types(&self.accepted_artifact_types)
    }
}

/// Opaque identity of one immutable verification execution binding.
///
/// Admission owns materialising the binding. The core deliberately retains only
/// stable identifiers and fingerprints: it must never contain provider
/// settings, endpoints, credentials, or provider-specific configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationExecutionBindingReference {
    pub binding_id: String,
    pub binding_digest: String,
    pub provider_id: String,
    pub provider_contract_revision: String,
}

impl VerificationExecutionBindingReference {
    pub fn validate(&self) -> Result<(), String> {
        require_identifier(&self.binding_id, "binding_id")?;
        require_identifier(&self.binding_digest, "binding_digest")?;
        require_identifier(&self.provider_id, "provider_id")?;
        require_identifier(
            &self.provider_contract_revision,
            "provider_contract_revision",
        )?;
        Ok(())
    }
}

/// Immutable runtime binding for one check selected at admission.
///
/// `settings_digest` is the one identifier here that may be empty. A check
/// needing no configuration to run has no settings to fingerprint, and that is
/// the ordinary shape of a check rather than a degenerate one. Every other
/// identifier names something that exists whenever resolution succeeded at all,
/// so an empty one there describes a resolution that did not happen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedVerificationCheck {
    pub check_id: String,
    pub selector_revision: String,
    #[serde(default)]
    pub accepted_artifact_types: Vec<String>,
    pub tool_id: String,
    pub tool_revision: String,
    pub tool_schema_digest: String,
    pub settings_digest: String,
    pub capability_contract_revision: String,
    pub execution_binding: VerificationExecutionBindingReference,
    pub deterministic: bool,
    pub idempotent: bool,
}

impl ResolvedVerificationCheck {
    pub fn validate(&self) -> Result<(), String> {
        require_identifier(&self.check_id, "check_id")?;
        require_identifier(&self.selector_revision, "selector_revision")?;
        require_identifier(&self.tool_id, "tool_id")?;
        require_identifier(&self.tool_revision, "tool_revision")?;
        require_identifier(&self.tool_schema_digest, "tool_schema_digest")?;
        require_identifier(
            &self.capability_contract_revision,
            "capability_contract_revision",
        )?;
        allow_absent_identifier(&self.settings_digest, "settings_digest")?;
        validate_accepted_artifact_types(&self.accepted_artifact_types)?;
        self.execution_binding.validate()
    }
}

/// Frozen ordered executable surface for one resolved verification binding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationExecutionPlan {
    pub checks: Vec<ResolvedVerificationCheck>,
}

impl VerificationExecutionPlan {
    pub fn validate(&self) -> Result<(), String> {
        for check in &self.checks {
            check.validate()?;
        }
        if self.checks.is_empty() {
            return Err("verification execution plan must contain at least one check".into());
        }
        let unique: HashSet<&str> = self
            .checks
            .iter()
            .map(|check| check.check_id.as_str())
            .collect();
        if unique.len() != self.checks.len() {
            return Err("verification execution plan contains duplicate check ids".into());
        }
        Ok(())
    }

    /// Return a deterministic integrity fingerprint for the resolved plan.
    pub fn digest(&self) -> String {
        canonical_digest(&serde_json::to_value(self).unwrap_or(Value::Null))
    }

    /// Return the canonical JSON-compatible form persisted with a run.
    pub fn snapshot(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Admission-time immutable binding between a policy revision and a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedVerificationBinding {
    pub profile_id: String,
    pub profile_revision: String,
    /// Read as absent rather than refused outright, so a binding that is wrong
    /// in more than one way says so about more than one of them.
    ///
    /// Nothing is admitted by this: a binding with no checks is refused by the
    /// correspondence rule below, which says what is actually wrong with it —
    /// that it retains no profile check. Refusing at the structural read
    /// instead would stop before the identifiers were looked at, and a caller
    /// that got both an empty identifier and a missing list would be told
    /// about only the list.
    #[serde(default)]
    pub profile_checks: Vec<VerificationCheckSelector>,
    pub execution_plan: VerificationExecutionPlan,
}

impl ResolvedVerificationBinding {
    pub fn validate(&self) -> Result<(), String> {
        require_identifier(&self.profile_id, "profile_id")?;
        require_identifier(&self.profile_revision, "profile_revision")?;
        for selector in &self.profile_checks {
            selector.validate()?;
        }
        self.execution_plan.validate()?;

        let selectors = &self.profile_checks;
        let resolved_checks = &self.execution_plan.checks;
        if selectors.is_empty() {
            return Err("verification binding must retain at least one profile check".into());
        }
        if selectors.len() != resolved_checks.len() {
            return Err(
                "verification binding profile checks and execution plan must have equal length"
                    .into(),
            );
        }
        let unique: HashSet<&str> = selectors
            .iter()
            .map(|selector| selector.check_id.as_str())
            .collect();
        if unique.len() != selectors.len() {
            return Err("verification binding contains duplicate profile check ids".into());
        }
        for (selector, resolved) in selectors.iter().zip(resolved_checks.iter()) {
            if selector.check_id != resolved.check_id {
                return Err(
                    "verification binding selector and execution plan check order differs".into(),
                );
            }
            if selector.revision != resolved.selector_revision {
                return Err(
                    "verification binding selector revision does not match resolved check".into(),
                );
            }
            if selector.revision != resolved.tool_revision {
                return Err(
                    "verification binding selector revision does not match resolved tool".into(),
                );
            }
            if selector.accepted_artifact_types != resolved.accepted_artifact_types {
                return Err(
                    "verification binding accepted artifact types do not match resolved check"
                        .into(),
                );
            }
        }
        Ok(())
    }

    /// Bind an exact immutable profile selection to its resolved tools.
    pub fn from_profile(
        profile: &VerificationProfile,
        execution_plan: VerificationExecutionPlan,
    ) -> Result<Self, String> {
        let binding = Self {
            profile_id: profile.profile_id.clone(),
            profile_revision: profile.revision.clone(),
            profile_checks: profile.checks.clone(),
            execution_plan,
        };
        binding.validate()?;
        Ok(binding)
    }

    /// Return a deterministic integrity fingerprint for the complete binding.
    pub fn digest(&self) -> String {
        canonical_digest(&serde_json::to_value(self).unwrap_or(Value::Null))
    }

    /// Return a self-authenticating JSON-compatible persisted envelope.
    pub fn snapshot(&self) -> Value {
        let mut envelope = serde_json::Map::new();
        envelope.insert(
            "binding".into(),
            serde_json::to_value(self).unwrap_or(Value::Null),
        );
        envelope.insert("digest".into(), Value::String(self.digest()));
        Value::Object(envelope)
    }

    /// Restore a persisted binding only if its admission digest still matches.
    pub fn from_snapshot(snapshot: &Value) -> Result<Self, String> {
        let envelope = snapshot.as_object().ok_or_else(|| {
            String::from("verification binding snapshot must contain exactly binding and digest")
        })?;
        if envelope.len() != 2
            || !envelope.contains_key("binding")
            || !envelope.contains_key("digest")
        {
            return Err(
                "verification binding snapshot must contain exactly binding and digest".into(),
            );
        }
        let persisted_digest = envelope["digest"]
            .as_str()
            .ok_or_else(|| String::from("verification binding snapshot digest must be a string"))?;
        if !envelope["binding"].is_object() {
            return Err("verification binding snapshot binding must be an object".into());
        }
        let binding: Self =
            serde_json::from_value(envelope["binding"].clone()).map_err(|e| e.to_string())?;
        binding.validate()?;
        if binding.digest() != persisted_digest {
            return Err("verification binding snapshot integrity digest does not match".into());
        }
        Ok(binding)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationBudget {
    pub max_repair_cycles: i64,
    pub max_tokens: i64,
    pub max_duration_ms: i64,
    pub max_cost_microunits: i64,
    pub max_concurrency: i64,
}

impl VerificationBudget {
    pub fn validate(&self) -> Result<(), String> {
        require_non_negative(self.max_repair_cycles, "max_repair_cycles")?;
        require_non_negative(self.max_tokens, "max_tokens")?;
        require_non_negative(self.max_duration_ms, "max_duration_ms")?;
        require_non_negative(self.max_cost_microunits, "max_cost_microunits")?;
        if self.max_concurrency < 1 {
            return Err("max_concurrency must be greater than or equal to 1".into());
        }
        Ok(())
    }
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

impl VerificationProfile {
    pub fn validate(&self) -> Result<(), String> {
        for check in &self.checks {
            check.validate()?;
        }
        self.budget.validate()?;
        let unique: HashSet<&str> = self
            .checks
            .iter()
            .map(|check| check.check_id.as_str())
            .collect();
        if unique.len() != self.checks.len() {
            return Err("verification profile contains duplicate check ids".into());
        }
        Ok(())
    }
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

impl VerificationFinding {
    pub fn validate(&self) -> Result<(), String> {
        for span in &self.citation_spans {
            span.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationResourceUse {
    pub tokens: i64,
    pub duration_ms: i64,
    pub cost_microunits: i64,
}

impl VerificationResourceUse {
    pub fn validate(&self) -> Result<(), String> {
        require_non_negative(self.tokens, "tokens")?;
        require_non_negative(self.duration_ms, "duration_ms")?;
        require_non_negative(self.cost_microunits, "cost_microunits")?;
        Ok(())
    }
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

impl VerificationCheckResult {
    pub fn validate(&self) -> Result<(), String> {
        for finding in &self.findings {
            finding.validate()?;
        }
        self.resource_use.validate()
    }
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

impl VerificationReport {
    pub fn validate(&self) -> Result<(), String> {
        for result in &self.results {
            result.validate()?;
        }
        Ok(())
    }
}

/// One atomic reader-facing projection of an approved sealed candidate.
///
/// This is deliberately not a delayed transcription of stream frames. It
/// contains only the immutable reader-facing blocks and declared artifacts from
/// the sealed candidate plus the durable decision that authorized them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateReleasedProjection {
    pub candidate_id: String,
    pub report_id: String,
    pub decision: ReleaseDecision,
    #[serde(default)]
    pub content_reference: Option<String>,
    #[serde(default)]
    pub content_blocks: Vec<CandidateContentBlock>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactDeclaration>,
    #[serde(default)]
    pub citations: Vec<CitationSpan>,
    pub evidence_ledger: EvidenceLedgerReference,
    pub delivery_mode: DeliveryMode,
}

impl CandidateReleasedProjection {
    pub fn validate(&self) -> Result<(), String> {
        for artifact in &self.artifacts {
            artifact.validate()?;
        }
        for citation in &self.citations {
            citation.validate()?;
        }
        if !matches!(
            self.decision,
            ReleaseDecision::Release | ReleaseDecision::Warn
        ) {
            return Err(
                "candidate release projection requires a release or warn decision".into(),
            );
        }
        validate_reader_facing_blocks(&self.content_blocks, "candidate release projection")
    }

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

    /// Return the stable JSON payload for a reader-facing projection.
    pub fn event_payload(&self) -> Value {
        let mut payload = serde_json::to_value(self).unwrap_or(Value::Null);
        strip_none(&mut payload, &OPAQUE_JSON_FIELDS);
        payload
    }
}

/// Single typed snapshot payload for optional verification runtime state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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

/// Reject references that do not belong to the attached immutable ledger.
pub fn require_known_evidence_record_ids<'a>(
    referenced_ids: impl Iterator<Item = &'a str>,
    record_ids: &HashSet<String>,
    context: &str,
) -> Result<(), String> {
    for referenced in referenced_ids {
        if !record_ids.contains(referenced) {
            return Err(format!("{context} references unknown evidence record ids"));
        }
    }
    Ok(())
}

/// What went wrong while moving a lifecycle to its next durable phase.
#[derive(Debug, Clone)]
pub enum LifecycleError {
    /// The phase change violates the transition table.
    Transition(InvalidVerificationTransitionError),
    /// The resulting lifecycle would break a semantic invariant.
    Invalid(String),
}

impl std::fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transition(err) => write!(f, "{err}"),
            Self::Invalid(message) => write!(f, "{message}"),
        }
    }
}

impl VerificationLifecycle {
    pub fn validate(&self) -> Result<(), String> {
        require_non_negative(self.repair_cycles, "repair_cycles")?;
        if let Some(ledger) = &self.ledger {
            ledger.validate()?;
        }
        if let Some(candidate) = &self.candidate {
            candidate.validate()?;
        }
        if let Some(report) = &self.report {
            report.validate()?;
        }
        let state = self.state;

        if self.candidate.is_some() && self.ledger.is_none() {
            return Err("lifecycle candidate and ledger must be present together".into());
        }
        // Evidence is collected before a candidate is sealed. Pickup is the
        // durable pause/recovery representation for an interrupted execution,
        // so it must retain an open ledger without making it appendable until
        // the lifecycle returns to executing.
        if self.candidate.is_none()
            && self.ledger.is_some()
            && !matches!(
                state,
                VerificationState::Executing | VerificationState::Pickup
            )
        {
            return Err(
                "an unsealed evidence ledger is valid only while executing or in pickup".into(),
            );
        }
        if self.candidate.is_some() && state == VerificationState::Executing {
            return Err("executing lifecycle must not contain a sealed candidate".into());
        }

        let candidate_required = matches!(
            state,
            VerificationState::CandidateReady
                | VerificationState::Verifying
                | VerificationState::RepairRequested
                | VerificationState::Released
                | VerificationState::Warned
                | VerificationState::Blocked
        );
        if candidate_required && self.candidate.is_none() {
            return Err(format!(
                "lifecycle state {} requires candidate and ledger",
                state.as_str()
            ));
        }

        let report_required = matches!(
            state,
            VerificationState::RepairRequested
                | VerificationState::Released
                | VerificationState::Warned
                | VerificationState::Blocked
        );
        let report_forbidden = matches!(
            state,
            VerificationState::NotRequested
                | VerificationState::Executing
                | VerificationState::CandidateReady
                | VerificationState::Verifying
                | VerificationState::Pickup
                | VerificationState::Failed
                | VerificationState::Cancelled
                | VerificationState::BudgetExhausted
        );
        if report_required && self.report.is_none() {
            return Err(format!(
                "lifecycle state {} requires a report",
                state.as_str()
            ));
        }
        if report_forbidden && self.report.is_some() {
            return Err(format!(
                "lifecycle state {} forbids a report",
                state.as_str()
            ));
        }

        let mut record_ids: HashSet<String> = HashSet::new();
        if let (Some(candidate), Some(ledger)) = (&self.candidate, &self.ledger) {
            let reference = &candidate.evidence_ledger;
            if reference.ledger_id != ledger.ledger_id || reference.digest != ledger.digest() {
                return Err(
                    "candidate evidence ledger reference does not match lifecycle ledger".into(),
                );
            }
            // A citation is answerable against anything the ledger can produce,
            // which is what it observed plus what it opened on top of.
            record_ids = ledger.answerable_record_ids();
            require_known_evidence_record_ids(
                candidate
                    .citations
                    .iter()
                    .map(|span| span.evidence_record_id.as_str()),
                &record_ids,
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
            require_known_evidence_record_ids(
                report
                    .results
                    .iter()
                    .flat_map(|result| result.findings.iter())
                    .flat_map(|finding| finding.evidence_record_ids.iter())
                    .map(String::as_str),
                &record_ids,
                "verification finding evidence",
            )?;
            require_known_evidence_record_ids(
                report
                    .results
                    .iter()
                    .flat_map(|result| result.findings.iter())
                    .flat_map(|finding| finding.citation_spans.iter())
                    .map(|span| span.evidence_record_id.as_str()),
                &record_ids,
                "verification finding citation",
            )?;
        }

        let required_decision = match state {
            VerificationState::Released => Some(ReleaseDecision::Release),
            VerificationState::Warned => Some(ReleaseDecision::Warn),
            VerificationState::Blocked => Some(ReleaseDecision::Block),
            _ => None,
        };
        if let (Some(required), Some(report)) = (required_decision, &self.report)
            && report.decision != required
        {
            return Err(format!(
                "lifecycle state {} requires {} decision",
                state.as_str(),
                required.as_str()
            ));
        }
        if self.restore_error.is_some() && state != VerificationState::Failed {
            return Err("restore_error is valid only for a failed lifecycle".into());
        }
        Ok(())
    }

    /// Return the next legal lifecycle state without mutating prior state.
    pub fn transition_to(&self, state: VerificationState) -> Result<Self, LifecycleError> {
        assert_verification_transition(self.state, state).map_err(LifecycleError::Transition)?;
        let mut payload = serde_json::to_value(self).unwrap_or(Value::Null);
        let map = payload
            .as_object_mut()
            .ok_or_else(|| LifecycleError::Invalid("lifecycle must be an object".into()))?;
        map.insert(
            "state".into(),
            Value::String(state.as_str().to_string()),
        );
        if state == VerificationState::Executing
            && (self.state == VerificationState::RepairRequested || self.candidate.is_some())
        {
            // A repair, or a pickup made after a candidate was sealed, starts a
            // new attempt. Retaining a sealed candidate while claiming execution
            // would make later evidence append ambiguous. An open-ledger pickup
            // is intentionally not cleared: it resumes the interrupted attempt.
            map.insert("ledger".into(), Value::Null);
            map.insert("candidate".into(), Value::Null);
        }
        if matches!(
            state,
            VerificationState::NotRequested
                | VerificationState::Executing
                | VerificationState::CandidateReady
                | VerificationState::Verifying
                | VerificationState::Pickup
                | VerificationState::Failed
                | VerificationState::Cancelled
                | VerificationState::BudgetExhausted
        ) {
            map.insert("report".into(), Value::Null);
        }
        let next: Self = serde_json::from_value(payload)
            .map_err(|e| LifecycleError::Invalid(e.to_string()))?;
        next.validate().map_err(LifecycleError::Invalid)?;
        Ok(next)
    }

    /// Atomically attach a report and enter its matching terminal decision state.
    pub fn terminalize(&self, report: VerificationReport) -> Result<Self, LifecycleError> {
        let terminal_state = match report.decision {
            ReleaseDecision::Release => VerificationState::Released,
            ReleaseDecision::Warn => VerificationState::Warned,
            ReleaseDecision::Block => VerificationState::Blocked,
        };
        assert_verification_transition(self.state, terminal_state)
            .map_err(LifecycleError::Transition)?;
        let next = Self {
            state: terminal_state,
            report: Some(report),
            ..self.clone()
        };
        next.validate().map_err(LifecycleError::Invalid)?;
        Ok(next)
    }

    /// Produce deterministic JSON-compatible state for a run snapshot.
    pub fn snapshot(&self) -> Value {
        let mut payload = serde_json::to_value(self).unwrap_or(Value::Null);
        strip_none(&mut payload, &OPAQUE_JSON_FIELDS);
        payload
    }

    /// Restore typed lifecycle state; malformed durable data fails closed.
    pub fn from_snapshot(value: &Value) -> Self {
        let failed = |reason: &str| Self {
            state: VerificationState::Failed,
            restore_error: Some(reason.to_string()),
            ..Self::default()
        };
        let Some(map) = value.as_object() else {
            return failed("verification snapshot is not an object");
        };
        if !map.contains_key("state") {
            return failed("verification snapshot is missing state");
        }
        match serde_json::from_value::<Self>(value.clone()) {
            Ok(restored) if restored.validate().is_ok() => restored,
            _ => failed("verification snapshot failed validation"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> RunTreeOrigin {
        RunTreeOrigin {
            run_id: "parent-1".into(),
            root_run_id: "parent-1".into(),
            depth: 0,
            parent_run_id: None,
            subagent_id: None,
        }
    }

    fn descendant_origin() -> RunTreeOrigin {
        RunTreeOrigin {
            run_id: "run-1".into(),
            root_run_id: "parent-1".into(),
            depth: 1,
            parent_run_id: Some("parent-1".into()),
            subagent_id: Some("child-1".into()),
        }
    }

    fn record() -> EvidenceRecord {
        EvidenceRecord {
            record_id: "record-1".into(),
            origin: descendant_origin(),
            producer_id: "trusted-producer".into(),
            producer_revision: "rev-1".into(),
            subject_id: "subject-1".into(),
            subject_reference: "ref-1".into(),
            digest: "content-digest".into(),
            observed_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            metadata: IndexMap::new(),
        }
    }

    fn ledger_with_record() -> EvidenceLedger {
        EvidenceLedger {
            ledger_id: "ledger-1".into(),
            attempt_owner: owner(),
            records: vec![],
            inherited: None,
        }
        .append(record())
        .unwrap()
    }

    fn candidate(ledger: &EvidenceLedger) -> CandidateBundle {
        CandidateBundle {
            candidate_id: "candidate-1".into(),
            run_id: "run-1".into(),
            generation_attempt: 1,
            content_reference: None,
            content_blocks: vec![CandidateContentBlock::Text(TextBlock::new(
                "candidate output",
                BlockVisibility::Public,
            ))],
            artifacts: vec![],
            requirements: RequirementsManifest {
                revision: "requirements-1".into(),
                requirements: IndexMap::new(),
            },
            evidence_ledger: EvidenceLedgerReference {
                ledger_id: ledger.ledger_id.clone(),
                digest: ledger.digest(),
            },
            citations: vec![],
            delivery_mode: DeliveryMode::Inline,
            reader_capabilities: vec![],
        }
    }

    fn report(candidate: &CandidateBundle, decision: ReleaseDecision) -> VerificationReport {
        VerificationReport {
            report_id: "report-1".into(),
            candidate_id: candidate.candidate_id.clone(),
            profile_id: "profile-1".into(),
            profile_revision: "profile-revision-1".into(),
            results: vec![VerificationCheckResult {
                check_id: "check-1".into(),
                revision: "revision-1".into(),
                status: VerificationCheckStatus::Passed,
                severity: VerificationSeverity::Info,
                findings: vec![],
                deterministic: true,
                idempotent: true,
                resource_use: VerificationResourceUse {
                    tokens: 0,
                    duration_ms: 0,
                    cost_microunits: 0,
                },
            }],
            decision,
        }
    }

    fn resolved_check(check_id: &str) -> ResolvedVerificationCheck {
        ResolvedVerificationCheck {
            check_id: check_id.into(),
            selector_revision: "tool-revision-a".into(),
            accepted_artifact_types: vec!["application/pdf".into()],
            tool_id: "opaque-tool-a".into(),
            tool_revision: "tool-revision-a".into(),
            tool_schema_digest: "schema-fingerprint-a".into(),
            settings_digest: "settings-fingerprint-a".into(),
            capability_contract_revision: "capability-revision-a".into(),
            execution_binding: VerificationExecutionBindingReference {
                binding_id: "opaque-binding-a".into(),
                binding_digest: "binding-fingerprint-a".into(),
                provider_id: "opaque-provider-a".into(),
                provider_contract_revision: "provider-contract-a".into(),
            },
            deterministic: true,
            idempotent: true,
        }
    }

    fn profile(check_id: &str) -> VerificationProfile {
        VerificationProfile {
            profile_id: "opaque-profile-a".into(),
            revision: "profile-revision-a".into(),
            enabled: true,
            mode: VerificationMode::Enforce,
            delivery: VerificationDelivery::Gated,
            checks: vec![VerificationCheckSelector {
                check_id: check_id.into(),
                revision: "tool-revision-a".into(),
                accepted_artifact_types: vec!["application/pdf".into()],
            }],
            budget: VerificationBudget {
                max_repair_cycles: 0,
                max_tokens: 0,
                max_duration_ms: 0,
                max_cost_microunits: 0,
                max_concurrency: 1,
            },
        }
    }

    #[test]
    fn root_origin_ok() {
        let o = owner();
        assert!(o.validate().is_ok());
        assert!(o.belongs_to_root("parent-1"));
    }

    #[test]
    fn terminal_set() {
        assert!(is_terminal_verification_state(VerificationState::Released));
        assert!(!is_terminal_verification_state(VerificationState::Executing));
    }

    #[test]
    fn transition_table() {
        assert!(
            assert_verification_transition(
                VerificationState::NotRequested,
                VerificationState::Executing
            )
            .is_ok()
        );
        assert!(
            assert_verification_transition(
                VerificationState::Released,
                VerificationState::Executing
            )
            .is_err()
        );
        assert!(
            assert_verification_transition(
                VerificationState::Released,
                VerificationState::Released
            )
            .is_ok()
        );
    }

    #[test]
    fn transition_table_matches_every_declared_edge() {
        use VerificationState::*;
        let legal: &[(VerificationState, &[VerificationState])] = &[
            (NotRequested, &[Executing, Cancelled]),
            (
                Executing,
                &[CandidateReady, Pickup, Failed, Cancelled, BudgetExhausted],
            ),
            (
                CandidateReady,
                &[Verifying, Released, Warned, Blocked, Pickup, Failed, Cancelled],
            ),
            (
                Verifying,
                &[
                    RepairRequested,
                    Released,
                    Warned,
                    Blocked,
                    Pickup,
                    Failed,
                    Cancelled,
                    BudgetExhausted,
                ],
            ),
            (
                RepairRequested,
                &[Executing, Pickup, Failed, Cancelled, BudgetExhausted],
            ),
            (
                Pickup,
                &[
                    Executing,
                    CandidateReady,
                    Verifying,
                    RepairRequested,
                    Failed,
                    Cancelled,
                    BudgetExhausted,
                ],
            ),
            (Released, &[]),
            (Warned, &[]),
            (Blocked, &[]),
            (Failed, &[]),
            (Cancelled, &[]),
            (BudgetExhausted, &[]),
        ];
        for (from, allowed) in legal {
            for to in VerificationState::ALL {
                let expected = to == *from || allowed.contains(&to);
                assert_eq!(
                    assert_verification_transition(*from, to).is_ok(),
                    expected,
                    "{} → {}",
                    from.as_str(),
                    to.as_str()
                );
            }
        }
    }

    #[test]
    fn reapplying_a_terminal_state_is_idempotent() {
        for state in VerificationState::ALL {
            assert!(assert_verification_transition(state, state).is_ok());
        }
    }

    #[test]
    fn transition_error_names_both_wire_values() {
        let err = assert_verification_transition(
            VerificationState::Released,
            VerificationState::Verifying,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid VerificationState transition: released → verifying"
        );
        assert_eq!(err.from_state, VerificationState::Released);
        assert_eq!(err.to_state, VerificationState::Verifying);
    }

    #[test]
    fn canonical_digest_matches_the_known_sha256_of_the_compact_encoding() {
        // sha256 of the empty string and of `{"a":1,"b":2}` in the compact,
        // key-sorted encoding both models and callers agree on.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let sorted = serde_json::json!({"a": 1, "b": 2});
        let reversed = serde_json::json!({"b": 2, "a": 1});
        assert_eq!(canonical_digest(&sorted), canonical_digest(&reversed));
        assert_eq!(
            canonical_digest(&sorted),
            sha256_hex(br#"{"a":1,"b":2}"#)
        );
    }

    /// The digests below are the fingerprints the reference implementation
    /// publishes for this exact content. They pin the whole encoding at once —
    /// key order, compact separators, unescaped UTF-8, the `Z`-suffixed
    /// timestamp, and dropping an absent inherited prefix rather than hashing a
    /// null — because a reference already issued against one of them has to keep
    /// matching content that never changed.
    #[test]
    fn published_digests_match_the_reference_fingerprints() {
        let root = RunTreeOrigin {
            run_id: "a".into(),
            root_run_id: "a".into(),
            depth: 0,
            parent_run_id: None,
            subagent_id: None,
        };
        let mut metadata = IndexMap::new();
        metadata.insert(
            "k".to_string(),
            serde_json::json!([1, {"z": "\u{fc}"}]),
        );
        let ledger = EvidenceLedger {
            ledger_id: "l1".into(),
            attempt_owner: root.clone(),
            records: vec![EvidenceRecord {
                record_id: "r1".into(),
                origin: root,
                producer_id: "p".into(),
                producer_revision: "pr".into(),
                subject_id: "s".into(),
                subject_reference: "sr".into(),
                digest: "d".into(),
                observed_at: DateTime::parse_from_rfc3339("2026-08-27T03:04:05.123456Z")
                    .unwrap()
                    .with_timezone(&Utc),
                metadata,
            }],
            inherited: None,
        };
        assert!(ledger.validate().is_ok());
        assert_eq!(
            ledger.digest(),
            "2f8bcc3e3db286c5c265c3b3236b9b7590a320fa13a54db632a149cc7daa5c08"
        );
        let with_prefix = EvidenceLedger {
            inherited: Some(InheritedEvidencePrefix {
                source_id: "s1".into(),
                record_ids: vec!["e1".into()],
                digest: "pd".into(),
            }),
            ..ledger
        };
        assert_eq!(
            with_prefix.digest(),
            "4e9b9439c8003edff45b0406ff18d0f83fa34bd84775f2344ae8c726d0fcd735"
        );

        let check = ResolvedVerificationCheck {
            check_id: "c".into(),
            selector_revision: "rv".into(),
            accepted_artifact_types: vec!["application/pdf".into()],
            tool_id: "t".into(),
            tool_revision: "rv".into(),
            tool_schema_digest: "sd".into(),
            settings_digest: String::new(),
            capability_contract_revision: "cr".into(),
            execution_binding: VerificationExecutionBindingReference {
                binding_id: "b".into(),
                binding_digest: "bd".into(),
                provider_id: "pv".into(),
                provider_contract_revision: "pcr".into(),
            },
            deterministic: true,
            idempotent: true,
        };
        let plan = VerificationExecutionPlan {
            checks: vec![check],
        };
        assert_eq!(
            plan.digest(),
            "637770ea0deb3964a881720c4b941ea6944e3131ef675642cb9eb08ccd53f848"
        );
        let binding = ResolvedVerificationBinding::from_profile(
            &VerificationProfile {
                profile_id: "pid".into(),
                revision: "rv".into(),
                enabled: true,
                mode: VerificationMode::Enforce,
                delivery: VerificationDelivery::Gated,
                checks: vec![VerificationCheckSelector {
                    check_id: "c".into(),
                    revision: "rv".into(),
                    accepted_artifact_types: vec!["application/pdf".into()],
                }],
                budget: VerificationBudget {
                    max_repair_cycles: 0,
                    max_tokens: 0,
                    max_duration_ms: 0,
                    max_cost_microunits: 0,
                    max_concurrency: 1,
                },
            },
            plan,
        )
        .unwrap();
        assert_eq!(
            binding.digest(),
            "94cd5241030c35a8389c729d716744b700f29fb035a07e92bed18acb8ca0369b"
        );
        assert_eq!(
            binding.snapshot()["digest"],
            Value::String(binding.digest())
        );
    }

    /// Every float below is spelled the way the reference encoding spells it,
    /// including the window where fixed notation gives way to exponential and
    /// the two-digit, always-signed exponent that follows.
    #[test]
    fn canonical_float_matches_the_reference_spelling() {
        for (value, expected) in [
            (0.0_f64, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (-2.5, "-2.5"),
            (100.0, "100.0"),
            (0.1, "0.1"),
            (1e-4, "0.0001"),
            (1e-5, "1e-05"),
            (2.5e-5, "2.5e-05"),
            (1e-7, "1e-07"),
            (1.2345e-7, "1.2345e-07"),
            (5e-324, "5e-324"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (1234.5678, "1234.5678"),
        ] {
            assert_eq!(canonical_float(value), expected, "{value:?}");
        }
        assert_eq!(
            canonical_encoding(&serde_json::json!({"b": 1e-5, "a": [1e-4, 1.0]})),
            r#"{"a":[0.0001,1.0],"b":1e-05}"#
        );
    }

    #[test]
    fn canonical_digest_separates_distinct_content() {
        assert_ne!(
            canonical_digest(&serde_json::json!({"a": 1})),
            canonical_digest(&serde_json::json!({"a": 2}))
        );
        assert_ne!(
            canonical_digest(&serde_json::json!("")),
            canonical_digest(&Value::Null)
        );
    }

    #[test]
    fn evidence_ledger_is_append_only_and_digest_is_stable() {
        let empty = EvidenceLedger {
            ledger_id: "ledger-1".into(),
            attempt_owner: owner(),
            records: vec![],
            inherited: None,
        };
        let ledger = empty.append(record()).unwrap();
        assert!(empty.records.is_empty());
        assert_eq!(ledger.records.len(), 1);
        assert_eq!(ledger.digest(), ledger.clone().digest());
        assert!(
            ledger
                .append(record())
                .unwrap_err()
                .contains("already exists")
        );
    }

    #[test]
    fn evidence_ledger_digest_ignores_an_absent_prefix() {
        let ledger = ledger_with_record();
        let mut content = serde_json::to_value(&ledger).unwrap();
        assert!(content.get("inherited").unwrap().is_null());
        content.as_object_mut().unwrap().remove("inherited");
        assert_eq!(ledger.digest(), canonical_digest(&content));
    }

    #[test]
    fn evidence_ledger_digest_covers_the_inherited_prefix() {
        let with_prefix = |record_id: &str| EvidenceLedger {
            ledger_id: "ledger-1".into(),
            attempt_owner: owner(),
            records: vec![],
            inherited: Some(InheritedEvidencePrefix {
                source_id: "source-1".into(),
                record_ids: vec![record_id.into()],
                digest: "prefix-digest".into(),
            }),
        };
        assert_eq!(
            with_prefix("earlier-1").digest(),
            with_prefix("earlier-1").digest()
        );
        assert_ne!(
            with_prefix("earlier-1").digest(),
            with_prefix("earlier-2").digest()
        );
        assert_ne!(
            with_prefix("earlier-1").digest(),
            EvidenceLedger {
                ledger_id: "ledger-1".into(),
                attempt_owner: owner(),
                records: vec![],
                inherited: None,
            }
            .digest()
        );
    }

    #[test]
    fn evidence_ledger_refuses_a_foreign_tree_and_two_positions_for_one_run() {
        let ledger = ledger_with_record();
        let mut foreign = record();
        foreign.record_id = "record-2".into();
        foreign.origin = RunTreeOrigin {
            run_id: "other-root".into(),
            root_run_id: "other-root".into(),
            depth: 0,
            parent_run_id: None,
            subagent_id: None,
        };
        assert!(
            ledger
                .append(foreign)
                .unwrap_err()
                .contains("outside the attempt owner's run tree")
        );

        let mut contradicting = record();
        contradicting.record_id = "record-2".into();
        contradicting.origin.parent_run_id = Some("someone-else".into());
        assert!(
            ledger
                .append(contradicting.clone())
                .unwrap_err()
                .contains("conflicts with a recorded origin")
        );

        let conflicting_ledger = EvidenceLedger {
            ledger_id: "ledger-1".into(),
            attempt_owner: owner(),
            records: vec![record(), contradicting],
            inherited: None,
        };
        assert!(
            conflicting_ledger
                .validate()
                .unwrap_err()
                .contains("conflicting origins for one run")
        );
    }

    #[test]
    fn inherited_prefix_may_not_restate_a_record_the_ledger_holds() {
        let ledger = EvidenceLedger {
            ledger_id: "ledger-1".into(),
            attempt_owner: owner(),
            records: vec![],
            inherited: Some(InheritedEvidencePrefix {
                source_id: "source-1".into(),
                record_ids: vec!["record-1".into()],
                digest: "prefix-digest".into(),
            }),
        };
        assert!(
            ledger
                .append(record())
                .unwrap_err()
                .contains("already exists")
        );
        let overlapping = EvidenceLedger {
            records: vec![record()],
            ..ledger
        };
        assert!(
            overlapping
                .validate()
                .unwrap_err()
                .contains("overlaps this ledger's own records")
        );
    }

    #[test]
    fn execution_plan_digest_changes_for_any_pinned_surface_change() {
        let baseline = VerificationExecutionPlan {
            checks: vec![resolved_check("opaque-check-a")],
        };
        let mut changed_check = resolved_check("opaque-check-a");
        changed_check.tool_revision = "tool-revision-b".into();
        let changed = VerificationExecutionPlan {
            checks: vec![changed_check],
        };
        assert_ne!(baseline.digest(), changed.digest());

        let mut rebound = resolved_check("opaque-check-a");
        rebound.execution_binding.binding_digest = "binding-fingerprint-b".into();
        assert_ne!(
            baseline.digest(),
            VerificationExecutionPlan {
                checks: vec![rebound]
            }
            .digest()
        );
    }

    #[test]
    fn declaring_no_settings_is_a_distinct_surface_from_declaring_some() {
        let mut without = resolved_check("opaque-check-a");
        without.settings_digest = String::new();
        without.accepted_artifact_types = vec![];
        assert!(without.validate().is_ok());
        let mut with = without.clone();
        with.settings_digest = "settings-fingerprint-a".into();
        assert_ne!(
            VerificationExecutionPlan {
                checks: vec![without]
            }
            .digest(),
            VerificationExecutionPlan {
                checks: vec![with]
            }
            .digest()
        );
    }

    #[test]
    fn a_check_identifier_never_accepts_a_blank_or_padded_value() {
        for value in [" ", "\t", "\n", " padded ", "padded ", " padded"] {
            let mut check = resolved_check("opaque-check-a");
            check.settings_digest = value.into();
            assert_eq!(
                check.validate().unwrap_err(),
                "settings_digest must not be empty or padded"
            );
            let mut check = resolved_check("opaque-check-a");
            check.tool_schema_digest = value.into();
            assert_eq!(
                check.validate().unwrap_err(),
                "tool_schema_digest must not be empty or padded"
            );
        }
        let mut check = resolved_check("opaque-check-a");
        check.tool_id = String::new();
        assert_eq!(
            check.validate().unwrap_err(),
            "tool_id must not be empty or padded"
        );
    }

    #[test]
    fn binding_snapshot_round_trips_and_rejects_tampering() {
        let plan = VerificationExecutionPlan {
            checks: vec![resolved_check("opaque-check-a")],
        };
        let binding =
            ResolvedVerificationBinding::from_profile(&profile("opaque-check-a"), plan.clone())
                .unwrap();
        let mut snapshot = binding.snapshot();
        let restored = ResolvedVerificationBinding::from_snapshot(&snapshot).unwrap();
        assert_eq!(restored, binding);
        assert_eq!(restored.execution_plan.digest(), plan.digest());

        snapshot["binding"]["profile_revision"] = Value::String("profile-revision-b".into());
        assert!(
            ResolvedVerificationBinding::from_snapshot(&snapshot)
                .unwrap_err()
                .contains("integrity digest")
        );

        let mut short = serde_json::Map::new();
        short.insert("binding".into(), Value::Null);
        assert!(
            ResolvedVerificationBinding::from_snapshot(&Value::Object(short))
                .unwrap_err()
                .contains("exactly binding and digest")
        );
    }

    #[test]
    fn binding_requires_exact_ordered_profile_selector_correspondence() {
        let profile_with_two = VerificationProfile {
            checks: vec![
                VerificationCheckSelector {
                    check_id: "opaque-check-a".into(),
                    revision: "tool-revision-a".into(),
                    accepted_artifact_types: vec!["application/pdf".into()],
                },
                VerificationCheckSelector {
                    check_id: "opaque-check-b".into(),
                    revision: "tool-revision-a".into(),
                    accepted_artifact_types: vec!["application/pdf".into()],
                },
            ],
            ..profile("opaque-check-a")
        };
        let reordered = VerificationExecutionPlan {
            checks: vec![
                resolved_check("opaque-check-b"),
                resolved_check("opaque-check-a"),
            ],
        };
        assert!(
            ResolvedVerificationBinding::from_profile(&profile_with_two, reordered)
                .unwrap_err()
                .contains("check order differs")
        );
        assert!(
            ResolvedVerificationBinding::from_profile(
                &profile("opaque-check-a"),
                VerificationExecutionPlan {
                    checks: vec![
                        resolved_check("opaque-check-a"),
                        resolved_check("opaque-check-b"),
                    ],
                },
            )
            .unwrap_err()
            .contains("equal length")
        );

        let mut mismatched = resolved_check("opaque-check-a");
        mismatched.accepted_artifact_types = vec![];
        assert!(
            ResolvedVerificationBinding::from_profile(
                &profile("opaque-check-a"),
                VerificationExecutionPlan {
                    checks: vec![mismatched]
                },
            )
            .unwrap_err()
            .contains("accepted artifact types")
        );
    }

    #[test]
    fn lifecycle_transition_supports_repair_pickup_and_idempotency() {
        let ledger = ledger_with_record();
        let bundle = candidate(&ledger);
        let ready = VerificationLifecycle {
            state: VerificationState::CandidateReady,
            ledger: Some(ledger.clone()),
            candidate: Some(bundle.clone()),
            ..VerificationLifecycle::default()
        };
        assert!(ready.validate().is_ok());
        assert_eq!(
            ready
                .transition_to(VerificationState::Verifying)
                .unwrap()
                .state,
            VerificationState::Verifying
        );

        let repairing = VerificationLifecycle {
            state: VerificationState::RepairRequested,
            ledger: Some(ledger),
            candidate: Some(bundle.clone()),
            report: Some(report(&bundle, ReleaseDecision::Release)),
            ..VerificationLifecycle::default()
        };
        let picked_up = repairing.transition_to(VerificationState::Pickup).unwrap();
        assert!(picked_up.report.is_none());
        let executing = picked_up
            .transition_to(VerificationState::Executing)
            .unwrap();
        assert!(executing.ledger.is_none());
        assert!(executing.candidate.is_none());
        assert_eq!(
            executing
                .transition_to(VerificationState::Executing)
                .unwrap(),
            executing
        );
    }

    #[test]
    fn an_open_ledger_survives_pickup_and_execution_resume() {
        let ledger = EvidenceLedger {
            ledger_id: "ledger-1".into(),
            attempt_owner: descendant_origin(),
            records: vec![],
            inherited: None,
        }
        .append(record())
        .unwrap();
        let executing = VerificationLifecycle {
            state: VerificationState::Executing,
            ledger: Some(ledger.clone()),
            ..VerificationLifecycle::default()
        };
        let pickup = executing.transition_to(VerificationState::Pickup).unwrap();
        let restored = VerificationLifecycle::from_snapshot(&pickup.snapshot());
        let resumed = restored.transition_to(VerificationState::Executing).unwrap();
        assert_eq!(resumed.ledger.as_ref(), Some(&ledger));
        assert!(resumed.candidate.is_none());
    }

    #[test]
    fn terminalize_attaches_the_report_and_enters_its_matching_state() {
        let ledger = ledger_with_record();
        let bundle = candidate(&ledger);
        let lifecycle = VerificationLifecycle {
            state: VerificationState::CandidateReady,
            ledger: Some(ledger),
            candidate: Some(bundle.clone()),
            ..VerificationLifecycle::default()
        };
        assert!(
            lifecycle
                .transition_to(VerificationState::Released)
                .is_err()
        );
        let released = lifecycle
            .terminalize(report(&bundle, ReleaseDecision::Release))
            .unwrap();
        assert_eq!(released.state, VerificationState::Released);
        assert_eq!(
            released.report.as_ref().map(|r| r.decision),
            Some(ReleaseDecision::Release)
        );
        assert!(matches!(
            released.terminalize(report(&bundle, ReleaseDecision::Warn)),
            Err(LifecycleError::Transition(_))
        ));
    }

    #[test]
    fn lifecycle_snapshot_round_trips_and_malformed_data_fails_closed() {
        let ledger = ledger_with_record();
        let bundle = candidate(&ledger);
        let lifecycle = VerificationLifecycle {
            state: VerificationState::RepairRequested,
            ledger: Some(ledger),
            candidate: Some(bundle.clone()),
            report: Some(report(&bundle, ReleaseDecision::Release)),
            repair_cycles: 1,
            restore_error: None,
        };
        let restored = VerificationLifecycle::from_snapshot(&lifecycle.snapshot());
        assert_eq!(restored, lifecycle);

        let malformed = VerificationLifecycle::from_snapshot(&serde_json::json!({"state": "unknown"}));
        assert_eq!(malformed.state, VerificationState::Failed);
        assert_eq!(
            malformed.restore_error.as_deref(),
            Some("verification snapshot failed validation")
        );
        assert_eq!(
            VerificationLifecycle::from_snapshot(&serde_json::json!({}))
                .restore_error
                .as_deref(),
            Some("verification snapshot is missing state")
        );
        assert_eq!(
            VerificationLifecycle::from_snapshot(&Value::String("nope".into()))
                .restore_error
                .as_deref(),
            Some("verification snapshot is not an object")
        );
        assert_eq!(
            VerificationLifecycle::from_snapshot(&serde_json::json!({"unknown": "dropped"}))
                .state,
            VerificationState::Failed
        );
    }

    #[test]
    fn lifecycle_semantic_invariants_bind_state_candidate_ledger_and_report() {
        let ledger = ledger_with_record();
        let bundle = candidate(&ledger);
        let released_report = report(&bundle, ReleaseDecision::Release);

        let bare = VerificationLifecycle {
            state: VerificationState::CandidateReady,
            ..VerificationLifecycle::default()
        };
        assert!(
            bare.validate()
                .unwrap_err()
                .contains("requires candidate and ledger")
        );

        let stray_ledger = VerificationLifecycle {
            state: VerificationState::Failed,
            ledger: Some(ledger.clone()),
            ..VerificationLifecycle::default()
        };
        assert!(
            stray_ledger
                .validate()
                .unwrap_err()
                .contains("unsealed evidence ledger")
        );

        let missing_report = VerificationLifecycle {
            state: VerificationState::Released,
            ledger: Some(ledger.clone()),
            candidate: Some(bundle.clone()),
            ..VerificationLifecycle::default()
        };
        assert!(
            missing_report
                .validate()
                .unwrap_err()
                .contains("requires a report")
        );

        let stray_report = VerificationLifecycle {
            state: VerificationState::Verifying,
            ledger: Some(ledger.clone()),
            candidate: Some(bundle.clone()),
            report: Some(released_report.clone()),
            ..VerificationLifecycle::default()
        };
        assert!(
            stray_report
                .validate()
                .unwrap_err()
                .contains("forbids a report")
        );

        let mismatched_decision = VerificationLifecycle {
            state: VerificationState::Released,
            ledger: Some(ledger.clone()),
            candidate: Some(bundle.clone()),
            report: Some(report(&bundle, ReleaseDecision::Block)),
            ..VerificationLifecycle::default()
        };
        assert!(
            mismatched_decision
                .validate()
                .unwrap_err()
                .contains("requires release decision")
        );

        let mut other_candidate = report(&bundle, ReleaseDecision::Release);
        other_candidate.candidate_id = "other".into();
        let mismatched_candidate = VerificationLifecycle {
            state: VerificationState::RepairRequested,
            ledger: Some(ledger.clone()),
            candidate: Some(bundle.clone()),
            report: Some(other_candidate),
            ..VerificationLifecycle::default()
        };
        assert!(
            mismatched_candidate
                .validate()
                .unwrap_err()
                .contains("candidate does not match")
        );

        let mut wrong_reference = bundle.clone();
        wrong_reference.evidence_ledger = EvidenceLedgerReference {
            ledger_id: "other".into(),
            digest: "other".into(),
        };
        let mismatched_ledger = VerificationLifecycle {
            state: VerificationState::CandidateReady,
            ledger: Some(ledger.clone()),
            candidate: Some(wrong_reference),
            ..VerificationLifecycle::default()
        };
        assert!(
            mismatched_ledger
                .validate()
                .unwrap_err()
                .contains("does not match lifecycle ledger")
        );

        let mut invented = bundle.clone();
        invented.citations = vec![CitationSpan {
            claim_id: "claim-1".into(),
            evidence_record_id: "never-observed".into(),
            start_offset: 0,
            end_offset: 1,
        }];
        let unknown_citation = VerificationLifecycle {
            state: VerificationState::CandidateReady,
            ledger: Some(ledger),
            candidate: Some(invented),
            ..VerificationLifecycle::default()
        };
        assert!(
            unknown_citation
                .validate()
                .unwrap_err()
                .contains("candidate citation references unknown")
        );
    }

    #[test]
    fn candidate_release_projection_requires_a_reader_facing_terminal_lifecycle() {
        let ledger = ledger_with_record();
        let bundle = candidate(&ledger);
        let lifecycle = VerificationLifecycle {
            state: VerificationState::CandidateReady,
            ledger: Some(ledger),
            candidate: Some(bundle.clone()),
            ..VerificationLifecycle::default()
        };
        assert!(
            CandidateReleasedProjection::from_lifecycle(&lifecycle)
                .unwrap_err()
                .contains("released or warned lifecycle")
        );

        let released = lifecycle
            .terminalize(report(&bundle, ReleaseDecision::Release))
            .unwrap();
        let projection = CandidateReleasedProjection::from_lifecycle(&released).unwrap();
        assert_eq!(projection.candidate_id, "candidate-1");
        assert_eq!(projection.report_id, "report-1");
        assert_eq!(projection.decision, ReleaseDecision::Release);

        let payload = projection.event_payload();
        assert!(payload.get("content_reference").is_none());
        assert_eq!(payload["delivery_mode"], Value::String("inline".into()));
    }

    #[test]
    fn candidate_refuses_operational_and_non_reader_visible_blocks() {
        let ledger = ledger_with_record();
        let mut bundle = candidate(&ledger);
        bundle.content_blocks = vec![];
        assert!(
            serde_json::from_value::<CandidateContentBlock>(serde_json::json!({
                "kind": "tool_result",
                "tool_call_id": "call-1",
                "content": "output",
            }))
            .unwrap_err()
            .to_string()
            .contains("reader-facing text or image references")
        );
        assert!(
            serde_json::from_value::<CandidateContentBlock>(serde_json::json!({"kind": "text"}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<CandidateContentBlock>(serde_json::json!({"text": "x"}))
                .is_ok()
        );

        for visibility in [BlockVisibility::Hidden, BlockVisibility::Debug] {
            let mut hidden = candidate(&ledger);
            hidden.content_blocks = vec![CandidateContentBlock::Text(TextBlock::new(
                "internal", visibility,
            ))];
            assert!(
                hidden
                    .validate()
                    .unwrap_err()
                    .contains("non-reader-visible text blocks")
            );
        }

        let mut empty = candidate(&ledger);
        empty.content_blocks = vec![];
        assert!(
            empty
                .validate()
                .unwrap_err()
                .contains("must declare content or an artifact")
        );
    }

    #[test]
    fn strip_none_leaves_caller_owned_json_untouched() {
        let mut payload = serde_json::json!({
            "kept": 1,
            "dropped": null,
            "metadata": {"explicit": null},
            "nested": {"dropped": null, "kept": 2},
        });
        strip_none(&mut payload, &OPAQUE_JSON_FIELDS);
        assert_eq!(
            payload,
            serde_json::json!({
                "kept": 1,
                "metadata": {"explicit": null},
                "nested": {"kept": 2},
            })
        );
    }
}
