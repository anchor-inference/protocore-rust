// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Workspace contract types and IWorkspace trait.

use indexmap::IndexMap;
use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Sentinel marking a base64-encoded [`WorkspaceUnit::content`] body in JSON.
pub const WORKSPACE_CONTENT_B64_PREFIX: &str = "base64:";

/// Default lifecycle for dump-once intermediate data.
pub const DEFAULT_WORKSPACE_LIFECYCLE: WorkspaceLifecycle = WorkspaceLifecycle::Scratch;

/// The scope a workspace unit is filed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceScope {
    Session,
    Task,
    Project,
    KnowledgeBase,
}

impl WorkspaceScope {
    pub const ALL: [WorkspaceScope; 4] = [
        Self::Session,
        Self::Task,
        Self::Project,
        Self::KnowledgeBase,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Task => "task",
            Self::Project => "project",
            Self::KnowledgeBase => "knowledge_base",
        }
    }

    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "session" => Some(Self::Session),
            "task" => Some(Self::Task),
            "project" => Some(Self::Project),
            "knowledge_base" => Some(Self::KnowledgeBase),
            _ => None,
        }
    }
}

/// How long a workspace unit lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceLifecycle {
    Scratch,
    Durable,
}

impl WorkspaceLifecycle {
    pub const ALL: [WorkspaceLifecycle; 2] = [Self::Scratch, Self::Durable];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scratch => "scratch",
            Self::Durable => "durable",
        }
    }

    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "scratch" => Some(Self::Scratch),
            "durable" => Some(Self::Durable),
            _ => None,
        }
    }
}

impl Default for WorkspaceLifecycle {
    fn default() -> Self {
        Self::Scratch
    }
}

/// Which branch an idempotent write took.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceWriteDecision {
    Created,
    Replaced,
    Unchanged,
}

impl WorkspaceWriteDecision {
    pub const ALL: [WorkspaceWriteDecision; 3] = [Self::Created, Self::Replaced, Self::Unchanged];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Replaced => "replaced",
            Self::Unchanged => "unchanged",
        }
    }

    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "created" => Some(Self::Created),
            "replaced" => Some(Self::Replaced),
            "unchanged" => Some(Self::Unchanged),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Path(String),
    #[error("{0}")]
    QuotaExceeded(String),
    #[error("{0}")]
    StoreUnavailable(String),
    #[error("{0}")]
    Conflict(String),
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WorkspaceValidationError(pub String);

/// Validate a workspace-relative path (fail-closed).
///
/// Rejects empty paths, control characters, backslashes, a leading `/`,
/// `..` segments, and empty segments (`a//b`).
pub fn validate_workspace_path(path: &str) -> Result<(), WorkspaceError> {
    if path.is_empty() || path.trim().is_empty() {
        return Err(WorkspaceError::Path("empty path denied".into()));
    }
    if path.chars().any(|c| (c as u32) < 0x20) {
        return Err(WorkspaceError::Path(format!(
            "control character denied: {path:?}"
        )));
    }
    if path.contains('\\') {
        return Err(WorkspaceError::Path(format!("backslash denied: {path:?}")));
    }
    if path.starts_with('/') {
        return Err(WorkspaceError::Path(format!(
            "absolute path denied: {path:?}"
        )));
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.iter().any(|p| *p == "..") {
        return Err(WorkspaceError::Path(format!(
            "parent-traversal denied: {path:?}"
        )));
    }
    if parts.iter().any(|p| p.is_empty()) {
        return Err(WorkspaceError::Path(format!(
            "empty segment denied: {path:?}"
        )));
    }
    Ok(())
}

/// Decode a JSON-mode content payload: `base64:` prefix, bare UTF-8 string,
/// integer byte array, or null.
pub fn decode_workspace_content(
    value: &Value,
) -> Result<Option<Vec<u8>>, WorkspaceValidationError> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(decode_content_str(s)?)),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let n = item.as_u64().ok_or_else(|| {
                    WorkspaceValidationError(
                        "WorkspaceUnit.content byte array must contain integers 0..255".into(),
                    )
                })?;
                if n > 255 {
                    return Err(WorkspaceValidationError(
                        "WorkspaceUnit.content byte array must contain integers 0..255".into(),
                    ));
                }
                out.push(n as u8);
            }
            Ok(Some(out))
        }
        _ => Err(WorkspaceValidationError(
            "WorkspaceUnit.content must be bytes, a string, or null".into(),
        )),
    }
}

/// Decode a string content body: prefixed standard base64, or UTF-8 text.
pub fn decode_content_str(s: &str) -> Result<Vec<u8>, WorkspaceValidationError> {
    if let Some(encoded) = s.strip_prefix(WORKSPACE_CONTENT_B64_PREFIX) {
        B64.decode(encoded).map_err(|_| {
            WorkspaceValidationError("WorkspaceUnit.content base64 body is malformed".into())
        })
    } else {
        Ok(s.as_bytes().to_vec())
    }
}

/// Encode body bytes as the JSON-mode `base64:` string.
pub fn encode_content_json(bytes: &[u8]) -> String {
    format!("{WORKSPACE_CONTENT_B64_PREFIX}{}", B64.encode(bytes))
}

mod content_as_b64 {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        value: &Option<Vec<u8>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            None => serializer.serialize_none(),
            Some(bytes) => serializer.serialize_str(&encode_content_json(bytes)),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<u8>>, D::Error> {
        let value = Option::<Value>::deserialize(deserializer)?;
        match value {
            None => Ok(None),
            Some(v) => decode_workspace_content(&v).map_err(serde::de::Error::custom),
        }
    }
}

/// A resolved `(scope, scope_key)` address. `scope_key` is required (min length 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceScopeRef {
    pub scope: WorkspaceScope,
    pub scope_key: String,
}

impl WorkspaceScopeRef {
    pub fn validate(&self) -> Result<(), WorkspaceValidationError> {
        if self.scope_key.is_empty() {
            return Err(WorkspaceValidationError(
                "scope_key must have min_length 1".into(),
            ));
        }
        Ok(())
    }

    pub fn as_tuple(&self) -> (String, String) {
        (self.scope.as_str().to_string(), self.scope_key.clone())
    }
}

fn default_lifecycle() -> WorkspaceLifecycle {
    WorkspaceLifecycle::Scratch
}

fn default_content_type() -> String {
    "text/plain; charset=utf-8".into()
}

fn default_version() -> i64 {
    1
}

/// A single workspace unit (one file-per-unit dump).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceUnit {
    pub id: String,
    pub tenant_id: String,
    pub scope: WorkspaceScope,
    pub scope_key: String,
    pub path: String,
    #[serde(default = "default_lifecycle")]
    pub lifecycle: WorkspaceLifecycle,
    pub size_bytes: i64,
    pub sha256: String,
    #[serde(default = "default_content_type")]
    pub content_type: String,
    #[serde(default)]
    pub searchable_text: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub metadata: IndexMap<String, Value>,
    #[serde(default)]
    pub source_refs: Vec<String>,
    #[serde(default)]
    pub embedding: Option<Vec<f64>>,
    #[serde(default, with = "content_as_b64")]
    pub content: Option<Vec<u8>>,
    #[serde(default = "default_version")]
    pub version: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub last_accessed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub access_count: i64,
}

impl WorkspaceUnit {
    pub fn validate(&self) -> Result<(), WorkspaceValidationError> {
        if self.scope_key.is_empty() {
            return Err(WorkspaceValidationError(
                "scope_key must have min_length 1".into(),
            ));
        }
        if self.size_bytes < 0 {
            return Err(WorkspaceValidationError("size_bytes must be >= 0".into()));
        }
        if self.version < 1 {
            return Err(WorkspaceValidationError("version must be >= 1".into()));
        }
        if self.access_count < 0 {
            return Err(WorkspaceValidationError("access_count must be >= 0".into()));
        }
        Ok(())
    }
}

/// Outcome of `IWorkspace::write`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceWriteOutcome {
    pub unit: WorkspaceUnit,
    pub decision: WorkspaceWriteDecision,
    #[serde(default)]
    pub evicted_paths: Vec<String>,
}

impl WorkspaceWriteOutcome {
    pub fn validate(&self) -> Result<(), WorkspaceValidationError> {
        self.unit.validate()
    }
}

/// A ranked search result from `IWorkspace::search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceHit {
    pub unit: WorkspaceUnit,
    pub score: f64,
}

impl WorkspaceHit {
    pub fn validate(&self) -> Result<(), WorkspaceValidationError> {
        self.unit.validate()
    }
}

/// Optional kwargs for [`IWorkspace::write`].
#[derive(Debug, Clone)]
pub struct WorkspaceWriteOpts {
    pub lifecycle: WorkspaceLifecycle,
    pub content_type: Option<String>,
    pub summary: Option<String>,
    pub metadata: Option<IndexMap<String, Value>>,
    pub source_refs: Option<Vec<String>>,
    pub max_bytes: Option<i64>,
    pub max_units_per_scope: Option<i64>,
    pub max_scope_bytes: Option<i64>,
    pub searchable_text_max_bytes: Option<i64>,
    pub expected_version: Option<i64>,
}

impl Default for WorkspaceWriteOpts {
    fn default() -> Self {
        Self {
            lifecycle: DEFAULT_WORKSPACE_LIFECYCLE,
            content_type: None,
            summary: None,
            metadata: None,
            source_refs: None,
            max_bytes: None,
            max_units_per_scope: None,
            max_scope_bytes: None,
            searchable_text_max_bytes: None,
            expected_version: None,
        }
    }
}

/// Optional kwargs for search.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceSearchOpts {
    pub scopes: Option<Vec<WorkspaceScope>>,
    pub scope_keys: Option<HashMap<WorkspaceScope, String>>,
    pub lifecycles: Option<Vec<WorkspaceLifecycle>>,
    pub limit: i64,
}

/// Optional kwargs for list.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceListOpts {
    pub lifecycles: Option<Vec<WorkspaceLifecycle>>,
    pub limit: i64,
    pub offset: i64,
}

#[async_trait::async_trait]
pub trait IWorkspace: Send + Sync {
    async fn write(
        &self,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        path: &str,
        content: &[u8],
        opts: WorkspaceWriteOpts,
    ) -> Result<WorkspaceWriteOutcome, WorkspaceError>;

    async fn read(
        &self,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        path: &str,
    ) -> Result<WorkspaceUnit, WorkspaceError>;

    async fn search(
        &self,
        tenant_id: &str,
        query: &str,
        opts: WorkspaceSearchOpts,
    ) -> Result<Vec<WorkspaceHit>, WorkspaceError>;

    async fn list(
        &self,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        opts: WorkspaceListOpts,
    ) -> Result<Vec<WorkspaceUnit>, WorkspaceError>;

    async fn delete(
        &self,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        path: &str,
        expected_version: Option<i64>,
    ) -> Result<bool, WorkspaceError>;

    async fn clear_scope(
        &self,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        lifecycles: Option<Vec<WorkspaceLifecycle>>,
    ) -> Result<i64, WorkspaceError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_unit(content: Option<Vec<u8>>) -> WorkspaceUnit {
        let now = crate::contracts::types::utc_now();
        WorkspaceUnit {
            id: "u".into(),
            tenant_id: "t".into(),
            scope: WorkspaceScope::Session,
            scope_key: "s".into(),
            path: "b.bin".into(),
            lifecycle: WorkspaceLifecycle::Scratch,
            size_bytes: content.as_ref().map(|c| c.len() as i64).unwrap_or(0),
            sha256: "0".repeat(64),
            content_type: "application/octet-stream".into(),
            searchable_text: String::new(),
            summary: None,
            metadata: IndexMap::new(),
            source_refs: vec![],
            embedding: None,
            content,
            version: 1,
            created_at: now,
            updated_at: now,
            last_accessed_at: None,
            access_count: 0,
        }
    }

    #[test]
    fn scope_enum_values() {
        assert_eq!(WorkspaceScope::KnowledgeBase.as_str(), "knowledge_base");
        let json = serde_json::to_string(&WorkspaceScope::KnowledgeBase).unwrap();
        assert_eq!(json, "\"knowledge_base\"");
        let back: WorkspaceScope = serde_json::from_str("\"knowledge_base\"").unwrap();
        assert_eq!(back, WorkspaceScope::KnowledgeBase);
    }

    #[test]
    fn lifecycle_default_is_scratch() {
        assert_eq!(DEFAULT_WORKSPACE_LIFECYCLE, WorkspaceLifecycle::Scratch);
        assert_eq!(WorkspaceLifecycle::default(), WorkspaceLifecycle::Scratch);
    }

    #[test]
    fn workspace_unit_non_utf8_content_json_round_trip() {
        let raw = vec![0xFF, 0xFE, 0x00, 0x80];
        let unit = sample_unit(Some(raw.clone()));
        let blob = serde_json::to_string(&unit).unwrap();
        assert!(blob.contains("base64:"));
        assert!(!blob.contains("255"));
        let rebuilt: WorkspaceUnit = serde_json::from_str(&blob).unwrap();
        assert_eq!(rebuilt.content, Some(raw));
    }

    #[test]
    fn workspace_unit_text_content_json_round_trip() {
        let unit = sample_unit(Some(b"hello world".to_vec()));
        let rebuilt: WorkspaceUnit =
            serde_json::from_str(&serde_json::to_string(&unit).unwrap()).unwrap();
        assert_eq!(rebuilt.content, Some(b"hello world".to_vec()));
    }

    #[test]
    fn workspace_unit_none_content_json_round_trip() {
        let unit = sample_unit(None);
        let rebuilt: WorkspaceUnit =
            serde_json::from_str(&serde_json::to_string(&unit).unwrap()).unwrap();
        assert_eq!(rebuilt.content, None);
    }

    #[test]
    fn workspace_unit_bare_utf8_string_loads() {
        let mut value = serde_json::to_value(sample_unit(None)).unwrap();
        value["content"] = Value::String("hello".into());
        let unit: WorkspaceUnit = serde_json::from_value(value).unwrap();
        assert_eq!(unit.content, Some(b"hello".to_vec()));
    }

    #[test]
    fn workspace_unit_malformed_base64_is_rejected() {
        let mut value = serde_json::to_value(sample_unit(None)).unwrap();
        value["content"] = Value::String("base64:!!!!".into());
        let err = serde_json::from_value::<WorkspaceUnit>(value).unwrap_err();
        assert!(err.to_string().contains("malformed"));
    }

    #[test]
    fn validate_workspace_path_rejects_unsafe() {
        for bad in [
            "/abs.txt",
            "../escape.txt",
            "a/../../etc",
            "back\\slash.txt",
            "",
            "a//b.txt",
            "a\r\nb.txt",
        ] {
            assert!(
                validate_workspace_path(bad).is_err(),
                "expected reject for {bad:?}"
            );
        }
        assert!(validate_workspace_path("notes/схема.md").is_ok());
        assert!(validate_workspace_path("orders.json").is_ok());
    }

    #[test]
    fn scope_ref_requires_non_empty_key() {
        let r = WorkspaceScopeRef {
            scope: WorkspaceScope::Session,
            scope_key: String::new(),
        };
        assert!(r.validate().is_err());
        let r = WorkspaceScopeRef {
            scope: WorkspaceScope::Session,
            scope_key: "s".into(),
        };
        assert_eq!(r.as_tuple(), ("session".into(), "s".into()));
    }

    #[test]
    fn scope_ref_round_trip_keeps_every_field() {
        let scope_ref = WorkspaceScopeRef {
            scope: WorkspaceScope::KnowledgeBase,
            scope_key: "kb-1".into(),
        };
        scope_ref.validate().unwrap();
        let dump = serde_json::to_value(&scope_ref).unwrap();
        assert_eq!(dump["scope"], "knowledge_base");
        assert_eq!(dump["scope_key"], "kb-1");
        let rebuilt: WorkspaceScopeRef = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, scope_ref);
    }

    #[test]
    fn write_outcome_round_trip_keeps_every_field() {
        let outcome = WorkspaceWriteOutcome {
            unit: sample_unit(None),
            decision: WorkspaceWriteDecision::Replaced,
            evicted_paths: vec!["old.txt".into()],
        };
        outcome.validate().unwrap();
        let dump = serde_json::to_value(&outcome).unwrap();
        assert_eq!(dump["decision"], "replaced");
        assert_eq!(dump["evicted_paths"], serde_json::json!(["old.txt"]));
        assert_eq!(dump["unit"]["path"], "b.bin");
        let rebuilt: WorkspaceWriteOutcome = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, outcome);
    }

    #[test]
    fn hit_round_trip_keeps_every_field() {
        let hit = WorkspaceHit {
            unit: sample_unit(None),
            score: 0.75,
        };
        hit.validate().unwrap();
        let dump = serde_json::to_value(&hit).unwrap();
        assert_eq!(dump["score"], 0.75);
        assert_eq!(dump["unit"]["id"], "u");
        let rebuilt: WorkspaceHit = serde_json::from_value(dump).unwrap();
        assert_eq!(rebuilt, hit);
    }

    #[test]
    fn unit_rejects_empty_scope_key_and_negative_size() {
        let mut unit = sample_unit(None);
        unit.scope_key.clear();
        assert!(unit.validate().is_err());
        unit.scope_key = "s".into();
        unit.size_bytes = -1;
        assert!(unit.validate().is_err());
    }
}
