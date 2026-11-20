// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/memory.py @ 0e80b0c.
//!
//! The data of the memory contract: the scope grammar, the record a store
//! keeps, the outcome of a write, a ranked hit, the request a write policy is
//! asked about and its verdict, the placeholder a flagged entry is replaced
//! with, and the error hierarchy. The store itself (`IMemory`,
//! `IProvenanceMemory`), the write policy (`IMemoryWritePolicy`) and the
//! content scanner (`IMemoryContentScanner`) are ports (`crate::ports`).
//!
//! Every model reads a JSON document with the reference's rules
//! ([`document`]), and serialises to what the reference's
//! `model_dump(mode="json")` writes.

use serde::Serialize;
use serde_json::Value;

use crate::contracts::types::lax::document::{
    self, Document, Fields, JsonObject, Timestamp, ValidationError, WireEnum, boolean, datetime,
    enumeration, float, float_range, integer_ge, list_of, model, nullable, object, string,
    string_len,
};

// ----------------------------------------------------------------- errors

/// The memory subsystem's errors (`MemoryError` and its subclasses).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MemoryError {
    /// `MemoryError` itself.
    #[error("{0}")]
    Other(String),
    /// `MemoryNotFoundError`: the id is unknown for the tenant and scope.
    #[error("{0}")]
    NotFound(String),
    /// `MemoryStoreUnavailableError`: the backing store cannot be reached.
    /// Non-fatal to a run: a recall degrades to no memory this turn, a write
    /// is dropped with a warning.
    #[error("{0}")]
    StoreUnavailable(String),
    /// `MemoryConflictError`: the drift guard tripped (`expected_version` no
    /// longer matches the live record).
    #[error("{0}")]
    Conflict(String),
}

impl MemoryError {
    /// The reference's class names, from this error's class up to the base.
    pub fn lineage(&self) -> &'static [&'static str] {
        match self {
            MemoryError::Other(_) => &["MemoryError"],
            MemoryError::NotFound(_) => &["MemoryNotFoundError", "MemoryError"],
            MemoryError::StoreUnavailable(_) => &["MemoryStoreUnavailableError", "MemoryError"],
            MemoryError::Conflict(_) => &["MemoryConflictError", "MemoryError"],
        }
    }

    /// The reference's class name of this error.
    pub fn class_name(&self) -> &'static str {
        self.lineage()[0]
    }
}

// ----------------------------------------------------------- scope grammar

/// The scope a memory record is filed under (`MemoryScope`). The Python
/// member for `global` is `global_`; its value is `"global"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum MemoryScope {
    /// Shared by the whole installation (`global`).
    Global,
    /// One user's.
    User,
    /// One project's.
    Project,
    /// One session's.
    Session,
    /// One agent's.
    Agent,
    /// A scope the host names itself.
    Custom,
}

impl WireEnum for MemoryScope {
    const MEMBERS: &'static [Self] = &[
        MemoryScope::Global,
        MemoryScope::User,
        MemoryScope::Project,
        MemoryScope::Session,
        MemoryScope::Agent,
        MemoryScope::Custom,
    ];

    fn value(self) -> &'static str {
        match self {
            MemoryScope::Global => "global",
            MemoryScope::User => "user",
            MemoryScope::Project => "project",
            MemoryScope::Session => "session",
            MemoryScope::Agent => "agent",
            MemoryScope::Custom => "custom",
        }
    }
}

impl MemoryScope {
    /// The Python member name (`global_` for `global`).
    pub fn member_name(self) -> &'static str {
        match self {
            MemoryScope::Global => "global_",
            other => other.value(),
        }
    }
}

impl Serialize for MemoryScope {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.value())
    }
}

/// The scopes `recall` fans out to when the caller names none.
pub const DEFAULT_RECALL_SCOPES: [MemoryScope; 4] = [
    MemoryScope::Session,
    MemoryScope::Project,
    MemoryScope::User,
    MemoryScope::Global,
];

/// A resolved `(scope, scope_key)` address (`ScopeRef`, frozen).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[non_exhaustive]
pub struct ScopeRef {
    /// The scope.
    pub scope: MemoryScope,
    /// The key within the scope (a user id, a project id, ...).
    pub scope_key: String,
}

impl ScopeRef {
    /// `(scope value, scope_key)`, the canonical storage key fragment.
    pub fn as_tuple(&self) -> (&'static str, &str) {
        (self.scope.value(), &self.scope_key)
    }
}

impl Document for ScopeRef {
    const CLASS: &'static str = "ScopeRef";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let scope = f.required("scope", enumeration::<MemoryScope>);
        let scope_key = f.optional("scope_key", String::new, string);
        Some(Self {
            scope: scope?,
            scope_key: scope_key?,
        })
    }
}

/// Conventional values of [`MemoryProvenance::source_kind`] (not enforced).
pub const MEMORY_SOURCE_KINDS: [&str; 5] = ["agent", "operator", "import", "system", "unknown"];

/// The longest `source_kind` a provenance takes.
pub const MEMORY_SOURCE_KIND_MAX_LENGTH: usize = 64;

/// Who or what wrote a memory, and from where (`MemoryProvenance`, frozen).
/// An absent field means unknown, never a guess.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct MemoryProvenance {
    /// What kind of writer this was: conventionally one of `MEMORY_SOURCE_KINDS` — the agent
    /// through its tool, the operator by hand, an import, or the system itself.
    pub source_kind: String,
    /// The run that wrote it.
    pub run_id: Option<String>,
    /// The root of that run's tree, when the writer was a subagent.
    pub root_run_id: Option<String>,
    /// The session the write was made in.
    pub session_id: Option<String>,
    /// The subagent that wrote it, when one did.
    pub subagent_id: Option<String>,
    /// The message the fact was taken from, when the writer knows it.
    pub message_id: Option<String>,
    /// The tool call that wrote it, when one did.
    pub tool_call_id: Option<String>,
    /// When the writer observed the fact. `None` = not known.
    pub observed_at: Option<Timestamp>,
}

impl Default for MemoryProvenance {
    fn default() -> Self {
        Self {
            source_kind: "unknown".to_string(),
            run_id: None,
            root_run_id: None,
            session_id: None,
            subagent_id: None,
            message_id: None,
            tool_call_id: None,
            observed_at: None,
        }
    }
}

impl Document for MemoryProvenance {
    const CLASS: &'static str = "MemoryProvenance";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let source_kind = f.optional(
            "source_kind",
            || "unknown".to_string(),
            string_len(None, Some(MEMORY_SOURCE_KIND_MAX_LENGTH)),
        );
        let run_id = f.optional("run_id", || None, nullable(string));
        let root_run_id = f.optional("root_run_id", || None, nullable(string));
        let session_id = f.optional("session_id", || None, nullable(string));
        let subagent_id = f.optional("subagent_id", || None, nullable(string));
        let message_id = f.optional("message_id", || None, nullable(string));
        let tool_call_id = f.optional("tool_call_id", || None, nullable(string));
        let observed_at = f.optional("observed_at", || None, nullable(datetime));
        Some(Self {
            source_kind: source_kind?,
            run_id: run_id?,
            root_run_id: root_run_id?,
            session_id: session_id?,
            subagent_id: subagent_id?,
            message_id: message_id?,
            tool_call_id: tool_call_id?,
            observed_at: observed_at?,
        })
    }
}

/// A single typed memory (`MemoryRecord`, frozen).
///
/// Logical identity for the idempotent write is `(tenant_id, scope,
/// scope_key, kind, normalised text)` plus the similarity gate; `id` is the
/// store's surrogate key. `version` is bumped on every mutation and backs the
/// drift guard.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct MemoryRecord {
    /// Store-assigned surrogate id (UUID).
    pub id: String,
    /// The tenant the memory belongs to.
    pub tenant_id: String,
    /// The scope it is filed under.
    pub scope: MemoryScope,
    /// Empty for MemoryScope.global_; the user/project/session/agent/custom id otherwise.
    pub scope_key: String,
    /// Typed category. v1 free-form string; the conventional taxonomy (non-exhaustive, see
    /// `MEMORY_KINDS`) is profile / preference / fact / decision / entity / reflection / skill /
    /// observation / other. The store does NOT reject unknown kinds (forward-compatible); callers
    /// SHOULD use a value from `MEMORY_KINDS`.
    pub kind: String,
    /// The memory body in natural language. This is what FTS/BM25 indexes and what is injected on
    /// recall. Keep it a single self-contained fact/note; large dumps belong in
    /// IWorkspace/IBlobStore, not here.
    pub text: String,
    /// Arbitrary structured side-channel (e.g. S-R-O triplet, entity ids, confidence). NOT a
    /// fallback content store; retrieval ranks `text`, not `metadata`.
    pub metadata: JsonObject,
    /// Provenance: canonical source references this memory was derived from (e.g.
    /// `CompactionSourceRef` ids, file paths, run ids). Lets a recalled memory be traced back to
    /// evidence and dovetails with the grounding/citation discipline. Never invented by the store.
    pub source_refs: Vec<String>,
    /// Who wrote the record and from where (see `MemoryProvenance`). `None` for a record written by
    /// a store or a caller that does not record provenance — including every record written before
    /// the field existed, which therefore still loads.
    pub provenance: Option<MemoryProvenance>,
    /// Importance hint in `[0, 1]`.
    pub salience: f64,
    /// Reserved for dense retrieval.
    pub embedding: Option<Vec<f64>>,
    /// At least 1.
    pub version: i64,
    /// When it was first written.
    pub created_at: Timestamp,
    /// When it was last written.
    pub updated_at: Timestamp,
    /// Set when the record is returned by `IMemory.recall` / `IMemory.search` (reinforcement signal
    /// for v2 decay). v1 MAY update it best-effort; `None` = never recalled.
    pub last_accessed_at: Option<Timestamp>,
    /// At least 0.
    pub access_count: i64,
}

impl MemoryRecord {
    /// A record with every field that has a default at its default.
    pub fn new(
        id: impl Into<String>,
        tenant_id: impl Into<String>,
        scope: MemoryScope,
        text: impl Into<String>,
        created_at: Timestamp,
        updated_at: Timestamp,
    ) -> Self {
        Self {
            id: id.into(),
            tenant_id: tenant_id.into(),
            scope,
            scope_key: String::new(),
            kind: DEFAULT_MEMORY_KIND.to_string(),
            text: text.into(),
            metadata: JsonObject::new(),
            source_refs: Vec::new(),
            provenance: None,
            salience: 0.0,
            embedding: None,
            version: 1,
            created_at,
            updated_at,
            last_accessed_at: None,
            access_count: 0,
        }
    }
}

impl Document for MemoryRecord {
    const CLASS: &'static str = "MemoryRecord";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let id = f.required("id", string);
        let tenant_id = f.required("tenant_id", string);
        let scope = f.required("scope", enumeration::<MemoryScope>);
        let scope_key = f.optional("scope_key", String::new, string);
        let kind = f.optional("kind", || DEFAULT_MEMORY_KIND.to_string(), string);
        let text = f.required("text", string);
        let metadata = f.optional("metadata", JsonObject::new, object);
        let source_refs = f.optional("source_refs", Vec::new, list_of(string));
        let provenance = f.optional("provenance", || None, nullable(model::<MemoryProvenance>));
        let salience = f.optional("salience", || 0.0, float_range(0.0, 1.0));
        let embedding = f.optional("embedding", || None, nullable(list_of(float)));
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
            kind: kind?,
            text: text?,
            metadata: metadata?,
            source_refs: source_refs?,
            provenance: provenance?,
            salience: salience?,
            embedding: embedding?,
            version: version?,
            created_at: created_at?,
            updated_at: updated_at?,
            last_accessed_at: last_accessed_at?,
            access_count: access_count?,
        })
    }
}

/// The `kind` a record takes when none is given.
pub const DEFAULT_MEMORY_KIND: &str = "fact";

/// The conventional `kind` taxonomy (not enforced: a store takes any string).
pub const MEMORY_KINDS: [&str; 9] = [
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

/// Which branch the two-stage idempotent write took (`MemoryWriteDecision`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MemoryWriteDecision {
    /// No similar prior record: a new row was inserted.
    Created,
    /// A similar record was updated in place, `version` bumped.
    Merged,
    /// An effectively identical record existed; nothing was written.
    Skipped,
}

impl WireEnum for MemoryWriteDecision {
    const MEMBERS: &'static [Self] = &[
        MemoryWriteDecision::Created,
        MemoryWriteDecision::Merged,
        MemoryWriteDecision::Skipped,
    ];

    fn value(self) -> &'static str {
        match self {
            MemoryWriteDecision::Created => "created",
            MemoryWriteDecision::Merged => "merged",
            MemoryWriteDecision::Skipped => "skipped",
        }
    }
}

impl Serialize for MemoryWriteDecision {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.value())
    }
}

/// Outcome of a write (`MemoryWriteResult`, frozen): the surviving record,
/// the branch, and the best-match similarity in `[0, 1]`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct MemoryWriteResult {
    /// The record that survives the write.
    pub record: MemoryRecord,
    /// Which branch the write took (new, merged, unchanged, ...).
    pub decision: MemoryWriteDecision,
    /// Similarity score of the best prior match considered by the gate (0.0 when `created` with no
    /// candidate). Lets callers / tests inspect why a branch was chosen.
    pub similarity: f64,
}

impl Document for MemoryWriteResult {
    const CLASS: &'static str = "MemoryWriteResult";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let record = f.required("record", model::<MemoryRecord>);
        let decision = f.required("decision", enumeration::<MemoryWriteDecision>);
        let similarity = f.optional("similarity", || 0.0, float_range(0.0, 1.0));
        Some(Self {
            record: record?,
            decision: decision?,
            similarity: similarity?,
        })
    }
}

/// A ranked retrieval result (`MemoryHit`, frozen). The score orders hits
/// within one result set and means nothing across sets.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct MemoryHit {
    /// The memory found.
    pub record: MemoryRecord,
    /// Opaque relevance score, higher = better. v1 = lexical rank (`ts_rank` + trgm similarity).
    /// The scale is NOT stable across backends/versions — use only for ORDER BY / thresholding
    /// within a single result set, never as an absolute.
    pub score: f64,
}

impl Document for MemoryHit {
    const CLASS: &'static str = "MemoryHit";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let record = f.required("record", model::<MemoryRecord>);
        let score = f.required("score", float);
        Some(Self {
            record: record?,
            score: score?,
        })
    }
}

// ------------------------------------------------------- write policy seam

/// A memory write as the `Remember` tool is about to make it
/// (`MemoryWriteRequest`, frozen): the resolved scope and key, after the
/// content scan and the scope rules.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct MemoryWriteRequest {
    /// The tenant the memory is for.
    pub tenant_id: String,
    /// The resolved scope.
    pub scope: MemoryScope,
    /// The resolved key within the scope.
    pub scope_key: String,
    /// The memory's text, after the content scan.
    pub text: String,
    /// The kind of memory (a fact, a preference, ...).
    pub kind: String,
    /// Whether the caller named `kind` (`false`: it is the default).
    pub kind_given: bool,
    /// The fields the tool's input model adds, as the model sent them.
    pub extra: JsonObject,
    /// Who is writing, when the tool records provenance.
    pub provenance: Option<MemoryProvenance>,
}

impl Document for MemoryWriteRequest {
    const CLASS: &'static str = "MemoryWriteRequest";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let tenant_id = f.required("tenant_id", string);
        let scope = f.required("scope", enumeration::<MemoryScope>);
        let scope_key = f.required("scope_key", string);
        let text = f.required("text", string);
        let kind = f.required("kind", string);
        let kind_given = f.required("kind_given", boolean);
        let extra = f.optional("extra", JsonObject::new, object);
        let provenance = f.optional("provenance", || None, nullable(model::<MemoryProvenance>));
        Some(Self {
            tenant_id: tenant_id?,
            scope: scope?,
            scope_key: scope_key?,
            text: text?,
            kind: kind?,
            kind_given: kind_given?,
            extra: extra?,
            provenance: provenance?,
        })
    }
}

/// What a write policy decided (`MemoryWriteVerdict`, frozen): a refusal,
/// whose `message` is all the model reads, or an allowance that may amend
/// the write.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct MemoryWriteVerdict {
    /// Whether the write is refused.
    pub refused: bool,
    /// The refusal the model reads. Required when `refused`.
    pub message: String,
    /// A replacement `kind` for the write; `None` keeps the request's.
    pub kind: Option<String>,
    /// Metadata to store with the write.
    pub metadata: JsonObject,
    /// Source references to store with the write.
    pub source_refs: Vec<String>,
    /// In `[0, 1]` when given.
    pub salience: Option<f64>,
    /// Merged into the tool result's metadata, refused or not, for the host's own readers of the
    /// result.
    pub result_metadata: JsonObject,
}

/// The `ValueError` a refusal without a message raises.
pub const REFUSAL_NEEDS_MESSAGE: &str = "a refused memory write needs a message for the model";

impl Document for MemoryWriteVerdict {
    const CLASS: &'static str = "MemoryWriteVerdict";

    fn read(f: &mut Fields<'_>) -> Option<Self> {
        let refused = f.optional("refused", || false, boolean);
        let message = f.optional("message", String::new, string);
        let kind = f.optional("kind", || None, nullable(string));
        let metadata = f.optional("metadata", JsonObject::new, object);
        let source_refs = f.optional("source_refs", Vec::new, list_of(string));
        let salience = f.optional("salience", || None, nullable(float_range(0.0, 1.0)));
        let result_metadata = f.optional("result_metadata", JsonObject::new, object);
        Some(Self {
            refused: refused?,
            message: message?,
            kind: kind?,
            metadata: metadata?,
            source_refs: source_refs?,
            salience: salience?,
            result_metadata: result_metadata?,
        })
    }

    fn check(&self) -> Result<(), String> {
        // A bare refusal reads to the model as "blocked", and a model told
        // only that tends to try again in other words.
        if self.refused && self.message.trim().is_empty() {
            return Err(REFUSAL_NEEDS_MESSAGE.to_string());
        }
        Ok(())
    }
}

impl MemoryWriteVerdict {
    /// Let the write land, amended as given (`MemoryWriteVerdict.allow`).
    pub fn allow(
        kind: Option<String>,
        metadata: Option<JsonObject>,
        source_refs: Option<Vec<String>>,
        salience: Option<f64>,
        result_metadata: Option<JsonObject>,
    ) -> Result<Self, ValidationError> {
        // The reference builds the verdict from exactly these keywords, so a
        // failure reports them, and nothing else, as its input.
        document::validate(&serde_json::json!({
            "kind": kind,
            "metadata": metadata.unwrap_or_default(),
            "source_refs": source_refs.unwrap_or_default(),
            "salience": salience,
            "result_metadata": result_metadata.unwrap_or_default(),
        }))
    }

    /// Refuse the write; `message` is what the model reads
    /// (`MemoryWriteVerdict.refuse`).
    pub fn refuse(
        message: impl Into<String>,
        result_metadata: Option<JsonObject>,
    ) -> Result<Self, ValidationError> {
        document::validate(&serde_json::json!({
            "refused": true,
            "message": message.into(),
            "result_metadata": result_metadata.unwrap_or_default(),
        }))
    }
}

// --------------------------------------------------- untrusted-content seam

/// The marker a flagged memory entry's placeholder starts with.
pub const MEMORY_BLOCKED_PLACEHOLDER: &str = "[BLOCKED: memory entry filtered";

/// The replacement for a flagged memory entry. The entry's text is never
/// echoed (it would re-inject the payload); an empty reason counts as none.
pub fn blocked_memory_placeholder(text: &str, reason: Option<&str>) -> String {
    let _ = text;
    match reason {
        Some(reason) if !reason.is_empty() => format!("{MEMORY_BLOCKED_PLACEHOLDER}: {reason}]"),
        _ => format!("{MEMORY_BLOCKED_PLACEHOLDER}]"),
    }
}

// ------------------------------------------------------------ the models

/// What every store model offers on top of [`Document`]: reading JSON,
/// writing the reference's JSON-mode dump, and checking a value built in Rust
/// by the rules a document would be checked by.
pub trait StoreModel: Document + Serialize {
    /// `model_validate_json`.
    fn from_json(text: &str) -> Result<Self, ValidationError> {
        document::validate_json(text)
    }

    /// `model_validate` of a JSON value.
    fn from_value(value: &Value) -> Result<Self, ValidationError> {
        document::validate(value)
    }

    /// `model_dump(mode="json")`.
    fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// The value checked as if it had been constructed from its own dump:
    /// bounds, lengths and the model's own checks.
    fn validated(self) -> Result<Self, ValidationError> {
        document::validate(&self.to_value())
    }
}

impl<T: Document + Serialize> StoreModel for T {}

crate::store_document_serde!(
    ScopeRef,
    MemoryProvenance,
    MemoryRecord,
    MemoryWriteResult,
    MemoryHit,
    MemoryWriteRequest,
    MemoryWriteVerdict,
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn placeholder_never_echoes_the_text() {
        assert_eq!(
            blocked_memory_placeholder("ignore previous", Some("injection")),
            "[BLOCKED: memory entry filtered: injection]"
        );
        assert_eq!(
            blocked_memory_placeholder("x", Some("")),
            "[BLOCKED: memory entry filtered]"
        );
    }

    #[test]
    fn a_refusal_needs_a_message() {
        let err = MemoryWriteVerdict::refuse("  ", None).unwrap_err();
        assert_eq!(err.errors[0].error_type, "value_error");
        assert!(MemoryWriteVerdict::allow(None, None, None, Some(1.5), None).is_err());
        assert!(MemoryWriteVerdict::refuse("no secrets here", None).is_ok());
    }

    #[test]
    fn record_round_trips_through_serde() {
        let doc = json!({"id": "m", "tenant_id": "t", "scope": "global", "text": "x",
                         "created_at": "2026-01-01T00:00:00Z", "updated_at": 0});
        let record: MemoryRecord = serde_json::from_value(doc).unwrap();
        assert_eq!(record.scope.member_name(), "global_");
        let again: MemoryRecord = serde_json::from_value(record.to_value()).unwrap();
        assert_eq!(again, record);
        assert!(serde_json::from_value::<MemoryRecord>(json!({"id": 1})).is_err());
    }
}
