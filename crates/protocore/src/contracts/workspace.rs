// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/workspace.py @ 5e0f073.
//!
//! The data of the workspace contract: the scope and lifecycle grammar, a
//! unit (one dump: its manifest and, when read, its body), the outcome of a
//! write, a ranked hit, and the error hierarchy. The store (`IWorkspace`) is
//! a port (`crate::ports`).
//!
//! A unit's body travels in JSON as `"base64:<standard base64>"`, which
//! round-trips any bytes; a JSON string without the prefix is read as UTF-8
//! text, as the reference reads it.

use base64::Engine;
use base64::alphabet::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::contracts::types::lax::document::{
    Document, ErrorLine, Fields, JsonObject, LocItem, Timestamp, WireEnum, datetime, enumeration,
    float, integer_ge, list_of, model, nullable, object, string, string_len,
};

/// The prefix of a base64-encoded body in JSON.
pub const WORKSPACE_CONTENT_B64_PREFIX: &str = "base64:";

/// The `ValueError` a malformed base64 body raises.
pub const MALFORMED_CONTENT: &str = "WorkspaceUnit.content base64 body is malformed";

/// Standard alphabet, padding required, trailing bits not checked:
/// `base64.b64decode(..., validate=True)`.
const B64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical)
        .with_decode_allow_trailing_bits(true),
);

// ----------------------------------------------------------------- errors

/// The workspace subsystem's errors (`WorkspaceError` and its subclasses).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum WorkspaceError {
    /// `WorkspaceError` itself.
    #[error("{0}")]
    Other(String),
    /// `WorkspaceNotFoundError`: no unit at the path for the tenant and scope.
    #[error("{0}")]
    NotFound(String),
    /// `WorkspacePathError`: the path is unsafe or malformed (fail-closed,
    /// never rewritten).
    #[error("{0}")]
    Path(String),
    /// `WorkspaceQuotaExceededError`: the write would pass a hard limit.
    #[error("{0}")]
    QuotaExceeded(String),
    /// `WorkspaceStoreUnavailableError`: the store cannot be reached
    /// (non-fatal to a run).
    #[error("{0}")]
    StoreUnavailable(String),
    /// `WorkspaceConflictError`: the drift guard tripped.
    #[error("{0}")]
    Conflict(String),
}

impl WorkspaceError {
    /// The reference's class names, from this error's class up to the base.
    pub fn lineage(&self) -> &'static [&'static str] {
        match self {
            WorkspaceError::Other(_) => &["WorkspaceError"],
            WorkspaceError::NotFound(_) => &["WorkspaceNotFoundError", "WorkspaceError"],
            WorkspaceError::Path(_) => &["WorkspacePathError", "WorkspaceError"],
            WorkspaceError::QuotaExceeded(_) => &["WorkspaceQuotaExceededError", "WorkspaceError"],
            WorkspaceError::StoreUnavailable(_) => {
                &["WorkspaceStoreUnavailableError", "WorkspaceError"]
            }
            WorkspaceError::Conflict(_) => &["WorkspaceConflictError", "WorkspaceError"],
        }
    }

    /// The reference's class name of this error.
    pub fn class_name(&self) -> &'static str {
        self.lineage()[0]
    }
}

// ------------------------------------------------- scope and lifecycle

/// The scope a unit is filed under (`WorkspaceScope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum WorkspaceScope {
    /// One session's.
    Session,
    /// One task's.
    Task,
    /// One project's.
    Project,
    /// A knowledge base's.
    KnowledgeBase,
}

impl WireEnum for WorkspaceScope {
    const MEMBERS: &'static [Self] = &[
        WorkspaceScope::Session,
        WorkspaceScope::Task,
        WorkspaceScope::Project,
        WorkspaceScope::KnowledgeBase,
    ];

    fn value(self) -> &'static str {
        match self {
            WorkspaceScope::Session => "session",
            WorkspaceScope::Task => "task",
            WorkspaceScope::Project => "project",
            WorkspaceScope::KnowledgeBase => "knowledge_base",
        }
    }
}

/// How long a unit lives (`WorkspaceLifecycle`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkspaceLifecycle {
    /// Ephemeral: the soft-cap garbage collector may evict it.
    Scratch,
    /// Kept until deleted.
    Durable,
}

impl WireEnum for WorkspaceLifecycle {
    const MEMBERS: &'static [Self] = &[WorkspaceLifecycle::Scratch, WorkspaceLifecycle::Durable];

    fn value(self) -> &'static str {
        match self {
            WorkspaceLifecycle::Scratch => "scratch",
            WorkspaceLifecycle::Durable => "durable",
        }
    }
}

/// Dump-once data is scratch unless said otherwise.
pub const DEFAULT_WORKSPACE_LIFECYCLE: WorkspaceLifecycle = WorkspaceLifecycle::Scratch;

/// Which branch an idempotent write took (`WorkspaceWriteDecision`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WorkspaceWriteDecision {
    /// No unit at the path: a new one was stored.
    Created,
    /// The unit at the path was replaced in place, `version` bumped.
    Replaced,
    /// Byte-identical body and no metadata or lifecycle change: a no-op.
    Unchanged,
}

impl WireEnum for WorkspaceWriteDecision {
    const MEMBERS: &'static [Self] = &[
        WorkspaceWriteDecision::Created,
        WorkspaceWriteDecision::Replaced,
        WorkspaceWriteDecision::Unchanged,
    ];

    fn value(self) -> &'static str {
        match self {
            WorkspaceWriteDecision::Created => "created",
            WorkspaceWriteDecision::Replaced => "replaced",
            WorkspaceWriteDecision::Unchanged => "unchanged",
        }
    }
}

macro_rules! serialize_as_value {
    ($($ty:ty),*) => {$(
        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.value())
            }
        }
    )*};
}

serialize_as_value!(WorkspaceScope, WorkspaceLifecycle, WorkspaceWriteDecision);

// ------------------------------------------------------- address and unit

/// A resolved `(scope, scope_key)` address (`WorkspaceScopeRef`, frozen);
/// the key is required for every scope.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[non_exhaustive]
pub struct WorkspaceScopeRef {
    /// The scope.
    pub scope: WorkspaceScope,
    /// At least one character.
    pub scope_key: String,
}

impl WorkspaceScopeRef {
    /// `(scope value, scope_key)`, the canonical storage key fragment.
    pub fn as_tuple(&self) -> (&'static str, &str) {
        (self.scope.value(), &self.scope_key)
    }
}

impl Document for WorkspaceScopeRef {
    const CLASS: &'static str = "WorkspaceScopeRef";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let scope = f.required("scope", enumeration::<WorkspaceScope>);
        let scope_key = f.required("scope_key", string_len(Some(1), None));
        Some(Self {
            scope: scope?,
            scope_key: scope_key?,
        })
    }
}

/// The content type a unit takes when none is given.
pub const DEFAULT_WORKSPACE_CONTENT_TYPE: &str = "text/plain; charset=utf-8";

/// One workspace unit (`WorkspaceUnit`, frozen): a manifest row and its
/// bounded body. `content` is populated only by a read (and on a write's
/// echo when asked for); list and search return the manifest alone.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct WorkspaceUnit {
    /// Store-assigned surrogate id (UUID).
    pub id: String,
    /// The tenant the unit belongs to.
    pub tenant_id: String,
    /// The scope it is filed under.
    pub scope: WorkspaceScope,
    /// At least one character.
    pub scope_key: String,
    /// Workspace-relative, forward slashes; unique in its scope.
    pub path: String,
    /// scratch (GC-eligible) or durable (kept). Default scratch for dump-once data.
    pub lifecycle: WorkspaceLifecycle,
    /// At least 0.
    pub size_bytes: i64,
    /// Hex sha256 of the body bytes. Lets a caller detect an unchanged re-write (idempotent no-op)
    /// and verify integrity on read.
    pub sha256: String,
    /// Best-effort MIME type of the body. Text bodies are FTS-indexed; binary bodies are stored but
    /// not text-searchable (their PATH still is).
    pub content_type: String,
    /// The text that `IWorkspace.search` indexes (FTS/BM25). For a text body this is (a bounded
    /// prefix of) the body; for a binary body it is empty (only the path/metadata are searchable).
    /// The store sets this from the body on write; callers never invent it.
    pub searchable_text: String,
    /// Optional one-line human/agent summary of what the unit contains (e.g. 'Top-50 orders by
    /// revenue, 2026 Q1'). Indexed alongside `searchable_text` so a search can match the gist of a
    /// dump even when the exact body tokens differ. Caller-supplied or None.
    pub summary: Option<String>,
    /// Arbitrary structured side-channel (e.g. the SQL that produced the dump, row counts, source
    /// table). NOT a fallback body store; search ranks `searchable_text`/`summary`, not `metadata`.
    pub metadata: JsonObject,
    /// Provenance: canonical source references the dump was derived from (file paths, run ids,
    /// query ids). Dovetails with the grounding / citation discipline. Never invented by the store.
    pub source_refs: Vec<String>,
    /// Reserved for dense retrieval.
    pub embedding: Option<Vec<f64>>,
    /// The body bytes. ONLY populated on `IWorkspace.read` (and on the `WorkspaceWriteOutcome` echo
    /// when the caller asked for it). `IWorkspace.list` / `IWorkspace.search` return units with
    /// `content=None` (manifest-only) — the whole point is files-over-inline: you fetch the body
    /// only when you actually need it.
    #[serde(serialize_with = "serialize_content")]
    pub content: Option<Vec<u8>>,
    /// At least 1.
    pub version: i64,
    /// When it was first written.
    pub created_at: Timestamp,
    /// When it was last written.
    pub updated_at: Timestamp,
    /// Set when the unit is returned by `IWorkspace.read` / `IWorkspace.search` (recency signal for
    /// the scratch GC's least-recently-accessed eviction). `None` = never read.
    pub last_accessed_at: Option<Timestamp>,
    /// At least 0.
    pub access_count: i64,
}

fn serialize_content<S: Serializer>(
    content: &Option<Vec<u8>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match content {
        None => serializer.serialize_none(),
        Some(bytes) => serializer.serialize_str(&encode_content(bytes)),
    }
}

/// A body as it travels in JSON: `base64:` and the standard encoding.
pub fn encode_content(bytes: &[u8]) -> String {
    format!("{WORKSPACE_CONTENT_B64_PREFIX}{}", B64.encode(bytes))
}

/// A body read out of JSON (the reference's `mode="before"` validator, then
/// `bytes`): a prefixed string is decoded, any other string is its UTF-8.
fn content(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<Option<Vec<u8>>> {
    match value {
        Value::Null => Some(None),
        Value::String(text) => match text.strip_prefix(WORKSPACE_CONTENT_B64_PREFIX) {
            Some(encoded) => match B64.decode(encoded) {
                Ok(bytes) => Some(Some(bytes)),
                Err(_) => {
                    let mut ctx = JsonObject::new();
                    ctx.insert("error".into(), Value::String(MALFORMED_CONTENT.into()));
                    errors.push(ErrorLine {
                        error_type: "value_error",
                        loc: at.to_vec(),
                        msg: format!("Value error, {MALFORMED_CONTENT}"),
                        input: value.clone(),
                        ctx: Some(ctx),
                    });
                    None
                }
            },
            None => Some(Some(text.as_bytes().to_vec())),
        },
        _ => {
            errors.push(ErrorLine {
                error_type: "bytes_type",
                loc: at.to_vec(),
                msg: "Input should be a valid bytes".into(),
                input: value.clone(),
                ctx: None,
            });
            None
        }
    }
}

impl Document for WorkspaceUnit {
    const CLASS: &'static str = "WorkspaceUnit";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let id = f.required("id", string);
        let tenant_id = f.required("tenant_id", string);
        let scope = f.required("scope", enumeration::<WorkspaceScope>);
        let scope_key = f.required("scope_key", string_len(Some(1), None));
        let path = f.required("path", string);
        let lifecycle = f.optional(
            "lifecycle",
            || DEFAULT_WORKSPACE_LIFECYCLE,
            enumeration::<WorkspaceLifecycle>,
        );
        let size_bytes = f.required("size_bytes", integer_ge(0));
        let sha256 = f.required("sha256", string);
        let content_type = f.optional(
            "content_type",
            || DEFAULT_WORKSPACE_CONTENT_TYPE.to_string(),
            string,
        );
        let searchable_text = f.optional("searchable_text", String::new, string);
        let summary = f.optional("summary", || None, nullable(string));
        let metadata = f.optional("metadata", JsonObject::new, object);
        let source_refs = f.optional("source_refs", Vec::new, list_of(string));
        let embedding = f.optional("embedding", || None, nullable(list_of(float)));
        let content = f.optional_before("content", || None, content);
        let version = f.optional("version", || 1, integer_ge(1));
        let created_at = f.required("created_at", datetime);
        let updated_at = f.required("updated_at", datetime);
        let last_accessed_at = f.optional("last_accessed_at", || None, nullable(datetime));
        let access_count = f.optional("access_count", || 0, integer_ge(0));
        Some(Self {
            id: id?,
            tenant_id: tenant_id?,
            scope: scope?,
            scope_key: scope_key?,
            path: path?,
            lifecycle: lifecycle?,
            size_bytes: size_bytes?,
            sha256: sha256?,
            content_type: content_type?,
            searchable_text: searchable_text?,
            summary: summary?,
            metadata: metadata?,
            source_refs: source_refs?,
            embedding: embedding?,
            content: content?,
            version: version?,
            created_at: created_at?,
            updated_at: updated_at?,
            last_accessed_at: last_accessed_at?,
            access_count: access_count?,
        })
    }
}

/// Outcome of a write (`WorkspaceWriteOutcome`, frozen): the surviving unit,
/// the branch, and the scratch paths the soft-cap collector evicted.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct WorkspaceWriteOutcome {
    /// The unit that survives the write.
    pub unit: WorkspaceUnit,
    /// Which branch the write took.
    pub decision: WorkspaceWriteDecision,
    /// Paths of scratch units the soft-cap GC evicted as a side effect of this write
    /// (least-recently-accessed first). Empty when the scope was within its cap. Lets the
    /// caller/model know a stale dump was reclaimed.
    pub evicted_paths: Vec<String>,
}

impl Document for WorkspaceWriteOutcome {
    const CLASS: &'static str = "WorkspaceWriteOutcome";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let unit = f.required("unit", model::<WorkspaceUnit>);
        let decision = f.required("decision", enumeration::<WorkspaceWriteDecision>);
        let evicted_paths = f.optional("evicted_paths", Vec::new, list_of(string));
        Some(Self {
            unit: unit?,
            decision: decision?,
            evicted_paths: evicted_paths?,
        })
    }
}

/// A ranked search result (`WorkspaceHit`, frozen), shaped as a memory hit.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct WorkspaceHit {
    /// The unit found.
    pub unit: WorkspaceUnit,
    /// Opaque relevance score, higher = better. v1 = lexical rank (`ts_rank` + trgm similarity).
    /// NOT stable across backends — use only for ORDER BY / thresholding within one result set.
    pub score: f64,
}

impl Document for WorkspaceHit {
    const CLASS: &'static str = "WorkspaceHit";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let unit = f.required("unit", model::<WorkspaceUnit>);
        let score = f.required("score", float);
        Some(Self {
            unit: unit?,
            score: score?,
        })
    }
}

crate::store_document_serde!(
    WorkspaceScopeRef,
    WorkspaceUnit,
    WorkspaceWriteOutcome,
    WorkspaceHit
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::memory::StoreModel;
    use serde_json::json;

    fn unit(content: Value) -> Value {
        json!({"id": "u", "tenant_id": "t", "scope": "task", "scope_key": "k", "path": "a.bin",
               "size_bytes": 4, "sha256": "x", "created_at": "2026-01-01T00:00:00Z",
               "updated_at": "2026-01-01T00:00:00Z", "content": content})
    }

    #[test]
    fn binary_bodies_round_trip() {
        let body = vec![0xff, 0xfe, 0x00, 0x80];
        let doc = unit(Value::String(encode_content(&body)));
        let read = WorkspaceUnit::from_value(&doc).unwrap();
        assert_eq!(read.content.as_deref(), Some(&body[..]));
        assert_eq!(read.to_value()["content"], json!("base64://4AgA=="));
        assert_eq!(WorkspaceUnit::from_value(&read.to_value()).unwrap(), read);
    }

    #[test]
    fn text_and_malformed_bodies() {
        let read = WorkspaceUnit::from_value(&unit(json!("héllo"))).unwrap();
        assert_eq!(read.content.as_deref(), Some("héllo".as_bytes()));
        let err = WorkspaceUnit::from_value(&unit(json!("base64:!!"))).unwrap_err();
        assert_eq!(
            err.errors[0].msg,
            format!("Value error, {MALFORMED_CONTENT}")
        );
        let err = WorkspaceUnit::from_value(&unit(json!("base64:QQ"))).unwrap_err();
        assert_eq!(err.errors[0].error_type, "value_error");
    }
}
