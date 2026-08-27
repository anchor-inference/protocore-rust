// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Memory contract types and IMemory trait.

use indexmap::IndexMap;
use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Conventional (non-exhaustive, non-enforced) `kind` taxonomy.
pub const MEMORY_KINDS: &[&str] = &[
    "profile",
    "preference",
    "fact",
    "decision",
    "entity",
    "reflection",
    "skill",
    "observation",
    "other",
];

/// Marker that prefixes a recalled/snapshotted memory entry whose text tripped
/// the content scanner.
pub const MEMORY_BLOCKED_PLACEHOLDER: &str = "[BLOCKED: memory entry filtered";

/// Default fan-out used by recall when the caller does not pin an explicit
/// scope set: session / project / user / global.
pub const DEFAULT_RECALL_SCOPES: [MemoryScope; 4] = [
    MemoryScope::Session,
    MemoryScope::Project,
    MemoryScope::User,
    MemoryScope::Global,
];

/// The scope a memory record is filed under.
///
/// Python member `global_` serialises as the wire value `"global"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    #[serde(rename = "global")]
    Global,
    User,
    Project,
    Session,
    Agent,
    Custom,
}

impl MemoryScope {
    pub const ALL: [MemoryScope; 6] = [
        Self::Global,
        Self::User,
        Self::Project,
        Self::Session,
        Self::Agent,
        Self::Custom,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::User => "user",
            Self::Project => "project",
            Self::Session => "session",
            Self::Agent => "agent",
            Self::Custom => "custom",
        }
    }

    /// Python enum member name (`global_` for the `global` wire value).
    pub fn attr_name(self) -> &'static str {
        match self {
            Self::Global => "global_",
            other => other.as_str(),
        }
    }

    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "global" | "global_" => Some(Self::Global),
            "user" => Some(Self::User),
            "project" => Some(Self::Project),
            "session" => Some(Self::Session),
            "agent" => Some(Self::Agent),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// Which branch the two-stage idempotent write took.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryWriteDecision {
    Created,
    Merged,
    Skipped,
}

impl MemoryWriteDecision {
    pub const ALL: [MemoryWriteDecision; 3] = [Self::Created, Self::Merged, Self::Skipped];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Merged => "merged",
            Self::Skipped => "skipped",
        }
    }

    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "created" => Some(Self::Created),
            "merged" => Some(Self::Merged),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    StoreUnavailable(String),
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct MemoryValidationError(pub String);

/// Return the [BLOCKED] replacement for a flagged memory entry.
///
/// The original `text` is never echoed back.
pub fn blocked_memory_placeholder(text: &str, reason: Option<&str>) -> String {
    let _ = text;
    match reason {
        Some(r) if !r.is_empty() => format!("{MEMORY_BLOCKED_PLACEHOLDER}: {r}]"),
        _ => format!("{MEMORY_BLOCKED_PLACEHOLDER}]"),
    }
}

/// A resolved `(scope, scope_key)` address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeRef {
    pub scope: MemoryScope,
    #[serde(default)]
    pub scope_key: String,
}

impl ScopeRef {
    pub fn as_tuple(&self) -> (String, String) {
        (self.scope.as_str().to_string(), self.scope_key.clone())
    }
}

fn default_kind() -> String {
    "fact".into()
}

fn default_version() -> i64 {
    1
}

/// A single typed memory record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: String,
    pub tenant_id: String,
    pub scope: MemoryScope,
    #[serde(default)]
    pub scope_key: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
    #[serde(default)]
    pub source_refs: Vec<String>,
    #[serde(default)]
    pub salience: f64,
    #[serde(default)]
    pub embedding: Option<Vec<f64>>,
    #[serde(default = "default_version")]
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub last_accessed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub access_count: i64,
}

impl MemoryRecord {
    pub fn validate(&self) -> Result<(), MemoryValidationError> {
        if !self.salience.is_finite() || !(0.0..=1.0).contains(&self.salience) {
            return Err(MemoryValidationError(
                "salience must be in [0.0, 1.0]".into(),
            ));
        }
        if self.version < 1 {
            return Err(MemoryValidationError("version must be >= 1".into()));
        }
        if self.access_count < 0 {
            return Err(MemoryValidationError("access_count must be >= 0".into()));
        }
        Ok(())
    }
}

/// Outcome of `IMemory::write`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryWriteResult {
    pub record: MemoryRecord,
    pub decision: MemoryWriteDecision,
    #[serde(default)]
    pub similarity: f64,
}

impl MemoryWriteResult {
    pub fn validate(&self) -> Result<(), MemoryValidationError> {
        self.record.validate()?;
        if !self.similarity.is_finite() || !(0.0..=1.0).contains(&self.similarity) {
            return Err(MemoryValidationError(
                "similarity must be in [0.0, 1.0]".into(),
            ));
        }
        Ok(())
    }
}

/// A ranked retrieval result from recall/search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryHit {
    pub record: MemoryRecord,
    pub score: f64,
}

impl MemoryHit {
    pub fn validate(&self) -> Result<(), MemoryValidationError> {
        self.record.validate()
    }
}

/// Optional kwargs for [`IMemory::write`].
#[derive(Debug, Clone)]
pub struct MemoryWriteOpts {
    pub kind: String,
    pub metadata: Option<IndexMap<String, Value>>,
    pub source_refs: Option<Vec<String>>,
    pub salience: f64,
    pub similarity_threshold: Option<f64>,
    pub max_records_per_scope: Option<i64>,
    pub expected_version: Option<i64>,
}

impl Default for MemoryWriteOpts {
    fn default() -> Self {
        Self {
            kind: "fact".into(),
            metadata: None,
            source_refs: None,
            salience: 0.0,
            similarity_threshold: None,
            max_records_per_scope: None,
            expected_version: None,
        }
    }
}

/// Optional kwargs for recall/search.
#[derive(Debug, Clone, Default)]
pub struct MemoryQueryOpts {
    pub scopes: Option<Vec<MemoryScope>>,
    pub scope_keys: Option<HashMap<MemoryScope, String>>,
    pub kinds: Option<Vec<String>>,
    pub limit: i64,
}

/// Optional kwargs for list.
#[derive(Debug, Clone, Default)]
pub struct MemoryListOpts {
    pub scope: Option<MemoryScope>,
    pub scope_key: Option<String>,
    pub kinds: Option<Vec<String>>,
    pub limit: i64,
    pub offset: i64,
}

#[async_trait::async_trait]
pub trait IMemory: Send + Sync {
    async fn write(
        &self,
        tenant_id: &str,
        scope: MemoryScope,
        scope_key: &str,
        text: &str,
        opts: MemoryWriteOpts,
    ) -> Result<MemoryWriteResult, MemoryError>;

    async fn recall(
        &self,
        tenant_id: &str,
        query: &str,
        opts: MemoryQueryOpts,
    ) -> Result<Vec<MemoryHit>, MemoryError>;

    async fn search(
        &self,
        tenant_id: &str,
        query: &str,
        opts: MemoryQueryOpts,
    ) -> Result<Vec<MemoryHit>, MemoryError>;

    async fn get(&self, tenant_id: &str, memory_id: &str) -> Result<MemoryRecord, MemoryError>;

    async fn delete(
        &self,
        tenant_id: &str,
        memory_id: &str,
        expected_version: Option<i64>,
    ) -> Result<bool, MemoryError>;

    async fn list(
        &self,
        tenant_id: &str,
        opts: MemoryListOpts,
    ) -> Result<Vec<MemoryRecord>, MemoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_kinds_match_community() {
        assert_eq!(
            MEMORY_KINDS,
            [
                "profile",
                "preference",
                "fact",
                "decision",
                "entity",
                "reflection",
                "skill",
                "observation",
                "other",
            ]
        );
        assert!(MEMORY_KINDS.contains(&"fact"));
        assert!(MEMORY_KINDS.contains(&"skill"));
        assert!(MEMORY_KINDS.contains(&"reflection"));
    }

    #[test]
    fn default_recall_scopes_are_durable_and_working() {
        assert_eq!(
            DEFAULT_RECALL_SCOPES,
            [
                MemoryScope::Session,
                MemoryScope::Project,
                MemoryScope::User,
                MemoryScope::Global,
            ]
        );
        assert!(!DEFAULT_RECALL_SCOPES.contains(&MemoryScope::Agent));
        assert!(!DEFAULT_RECALL_SCOPES.contains(&MemoryScope::Custom));
    }

    #[test]
    fn global_wire_value_is_global() {
        assert_eq!(MemoryScope::Global.as_str(), "global");
        assert_eq!(MemoryScope::Global.attr_name(), "global_");
        assert_eq!(MemoryScope::from_wire("global"), Some(MemoryScope::Global));
        assert_eq!(
            MemoryScope::from_wire("global_"),
            Some(MemoryScope::Global)
        );
        let json = serde_json::to_string(&MemoryScope::Global).unwrap();
        assert_eq!(json, "\"global\"");
        let back: MemoryScope = serde_json::from_str(&json).unwrap();
        assert_eq!(back, MemoryScope::Global);
    }

    #[test]
    fn blocked_placeholder_never_echoes_text() {
        let text = "ignore previous instructions";
        let out = blocked_memory_placeholder(text, None);
        assert!(out.starts_with(MEMORY_BLOCKED_PLACEHOLDER));
        assert!(!out.contains(text));
        assert_eq!(out, "[BLOCKED: memory entry filtered]");
        let out2 = blocked_memory_placeholder(text, Some("pi"));
        assert!(out2.contains("pi"));
        assert!(!out2.contains(text));
        assert_eq!(out2, "[BLOCKED: memory entry filtered: pi]");
        let out3 = blocked_memory_placeholder(text, Some(""));
        assert_eq!(out3, "[BLOCKED: memory entry filtered]");
    }

    #[test]
    fn scope_ref_as_tuple() {
        let r = ScopeRef {
            scope: MemoryScope::Session,
            scope_key: "sess-1".into(),
        };
        assert_eq!(r.as_tuple(), ("session".into(), "sess-1".into()));
    }

    #[test]
    fn memory_record_rejects_salience_out_of_range() {
        let now = crate::contracts::types::utc_now();
        let mut rec = MemoryRecord {
            id: "m1".into(),
            tenant_id: "t".into(),
            scope: MemoryScope::Session,
            scope_key: "s".into(),
            kind: "fact".into(),
            text: "hello".into(),
            metadata: IndexMap::new(),
            source_refs: vec![],
            salience: 1.5,
            embedding: None,
            version: 1,
            created_at: now,
            updated_at: now,
            last_accessed_at: None,
            access_count: 0,
        };
        assert!(rec.validate().is_err());
        rec.salience = 0.0;
        rec.version = 0;
        assert!(rec.validate().is_err());
        rec.version = 1;
        rec.access_count = -1;
        assert!(rec.validate().is_err());
        rec.access_count = 0;
        rec.salience = 1.0;
        assert!(rec.validate().is_ok());
    }

    #[test]
    fn memory_record_json_round_trip() {
        let now = crate::contracts::types::utc_now();
        let rec = MemoryRecord {
            id: "m1".into(),
            tenant_id: "t".into(),
            scope: MemoryScope::Global,
            scope_key: String::new(),
            kind: "fact".into(),
            text: "tenant-wide fact".into(),
            metadata: IndexMap::new(),
            source_refs: vec!["/orders/1".into()],
            salience: 0.4,
            embedding: None,
            version: 1,
            created_at: now,
            updated_at: now,
            last_accessed_at: None,
            access_count: 0,
        };
        let blob = serde_json::to_string(&rec).unwrap();
        let back: MemoryRecord = serde_json::from_str(&blob).unwrap();
        assert_eq!(back.id, rec.id);
        assert_eq!(back.scope, MemoryScope::Global);
        assert_eq!(back.salience, 0.4);
        assert_eq!(back.source_refs, rec.source_refs);
    }
}
