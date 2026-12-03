// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The stores a turn reads and writes: skills, blobs, runs, sessions, todos,
//! search, memory, workspace, subagent dispatch, runtime constants.
//!
//! Keyword arguments of the pin are gathered into `…Args` structs whose
//! `Default` is the pin's defaults.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::contract::{
    BlobMetadata, Hit, IndexDoc, MemoryHit, MemoryProvenance, MemoryRecord, MemoryScope,
    MemoryWriteRequest, MemoryWriteResult, MemoryWriteVerdict, Message, Run, RunStatus, Session,
    SharedLoopConstants, SkillBundle, SkillFileRef, SkillIndexEntry, SkillManifest,
    SkillUpsertInput, SubagentDef, SubagentHandle, SubagentTask, Todo, WorkspaceHit,
    WorkspaceLifecycle, WorkspaceScope, WorkspaceUnit, WorkspaceWriteOutcome,
};
use super::drive::{CallCx, PortStream};
use super::{PortError, PortFuture};

/// `ISkillStore` (`contracts/skills.py:96`).
pub trait SkillStore: Send + Sync {
    /// `async def list(account_id)` (`:108`).
    fn list<'a>(&'a self, cx: &CallCx, account_id: &str) -> PortFuture<'a, Vec<SkillIndexEntry>>;
    /// `async def load(account_id, skill_id) -> SkillBundle` (`:112`).
    fn load<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
    ) -> PortFuture<'a, SkillBundle>;
    /// `async def upsert(account_id, manifest, body)` (`:116`).
    fn upsert<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        manifest: SkillManifest,
        body: String,
    ) -> PortFuture<'a, ()>;
    /// `async def create(account_id, payload) -> SkillIndexEntry` (`:120`).
    fn create<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        payload: SkillUpsertInput,
    ) -> PortFuture<'a, SkillIndexEntry>;
    /// `async def update(account_id, skill_id, payload)` (`:124`).
    fn update<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
        payload: SkillUpsertInput,
    ) -> PortFuture<'a, SkillIndexEntry>;
    /// `async def delete(account_id, skill_id)` (`:133`).
    fn delete<'a>(&'a self, cx: &CallCx, account_id: &str, skill_id: &str) -> PortFuture<'a, ()>;
    /// `async def set_enabled(account_id, skill_id, *, enabled)` (`:137`).
    fn set_enabled<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
        enabled: bool,
    ) -> PortFuture<'a, ()>;
    /// `async def list_subset(account_id, names)` (`:141`).
    fn list_subset<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        names: Vec<String>,
    ) -> PortFuture<'a, Vec<SkillIndexEntry>>;
    /// `async def list_enabled_subset(account_id, names)` (`:157`).
    fn list_enabled_subset<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        names: Vec<String>,
    ) -> PortFuture<'a, Vec<SkillIndexEntry>>;
    /// `async def list_files(account_id, skill_id)` (`:174`).
    fn list_files<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
    ) -> PortFuture<'a, Vec<SkillFileRef>>;
    /// `async def load_file(account_id, skill_id, path) -> bytes | None`
    /// (`:189`).
    fn load_file<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
        path: &str,
    ) -> PortFuture<'a, Option<Vec<u8>>>;
}

/// `IBlobStore` (`contracts/blob.py:27`, an ABC).
pub trait BlobStore: Send + Sync {
    /// `async def put(tenant_id, content, *, content_type=
    /// "application/octet-stream", metadata=None) -> BlobMetadata` (`:41`).
    fn put<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> PortFuture<'a, BlobMetadata>;
    /// [`put`](Self::put) as the dispatcher spells it for a tool's image
    /// (`tool_dispatch.py:2301`): `tenant_id` and `content` positional, the
    /// rest by keyword. Every other caller of the reference passes all four
    /// by keyword, which is how [`put`](Self::put) is called; only a port
    /// whose callee can tell the two apart (a host's object) overrides this.
    fn put_positional<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> PortFuture<'a, BlobMetadata> {
        self.put(cx, tenant_id, content, content_type, metadata)
    }
    /// `async def get(tenant_id, ref) -> bytes` (`:52`).
    fn get<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, Vec<u8>>;
    /// `def get_stream(tenant_id, ref) -> AsyncIterator[bytes]` (`:56`).
    fn get_stream(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> Result<Box<dyn PortStream<Vec<u8>>>, PortError>;
    /// `async def head(tenant_id, ref) -> BlobMetadata` (`:64`).
    fn head<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> PortFuture<'a, BlobMetadata>;
    /// `async def exists(tenant_id, ref) -> bool` (`:68`).
    fn exists<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, bool>;
    /// `async def delete(tenant_id, ref) -> bool` (`:72`).
    fn delete<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, bool>;
    /// `async def list_prefix(tenant_id, prefix, *, limit=1000)` (`:76`).
    fn list_prefix<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        prefix: &str,
        limit: i64,
    ) -> PortFuture<'a, Vec<BlobMetadata>>;
}

/// The default `content_type` of `IBlobStore.put` (`contracts/blob.py:46`).
pub const BLOB_DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";
/// The default `limit` of `IBlobStore.list_prefix` (`contracts/blob.py:81`).
pub const BLOB_LIST_DEFAULT_LIMIT: i64 = 1000;
/// The default `limit` of `IRunStore.list` (`contracts/run.py:48`).
pub const RUN_LIST_DEFAULT_LIMIT: i64 = 100;
/// The default `by` of `IRunToolErrorCounter.increment_tool_errors_count`
/// (`contracts/run.py:78`).
pub const TOOL_ERRORS_DEFAULT_STEP: i64 = 1;
/// The default `by` of
/// `IRunRefusedCallCounter.increment_refused_tool_calls_count`
/// (`contracts/run.py:105`).
pub const REFUSED_TOOL_CALLS_DEFAULT_STEP: i64 = 1;
/// The default `limit` of `ISessionStore.list_messages`
/// (`contracts/session.py:41`).
pub const SESSION_MESSAGES_DEFAULT_LIMIT: i64 = 200;
/// The default `limit` of `ISearchIndex.search` (`contracts/search.py:48`).
pub const SEARCH_DEFAULT_LIMIT: i64 = 20;

/// `IRunStore` (`contracts/run.py:33`).
pub trait RunStore: Send + Sync {
    /// `async def create(run)` (`:36`).
    fn create<'a>(&'a self, cx: &CallCx, run: Run) -> PortFuture<'a, ()>;
    /// `async def get(run_id, tenant_id) -> Run` (`:40`).
    fn get<'a>(&'a self, cx: &CallCx, run_id: &str, tenant_id: &str) -> PortFuture<'a, Run>;
    /// `async def update_status(run_id, tenant_id, status)` (`:44`).
    fn update_status<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        status: RunStatus,
    ) -> PortFuture<'a, ()>;
    /// `async def list(tenant_id, *, filters=None, limit=100)` (`:48`).
    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        filters: Option<Map<String, Value>>,
        limit: i64,
    ) -> PortFuture<'a, Vec<Run>>;
    /// `async def flush_terminal(run_id, tenant_id, detail_blob_ref)`
    /// (`:58`).
    fn flush_terminal<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        detail_blob_ref: &str,
    ) -> PortFuture<'a, ()>;
}

/// `IRunToolErrorCounter` (`contracts/run.py:69`).
pub trait RunToolErrorCounter: Send + Sync {
    /// `async def increment_tool_errors_count(run_id, by=1)` (`:78`).
    fn increment_tool_errors_count<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        by: i64,
    ) -> PortFuture<'a, ()>;
}

/// `IRunRefusedCallCounter` (`contracts/run.py:89`).
pub trait RunRefusedCallCounter: Send + Sync {
    /// `async def increment_refused_tool_calls_count(run_id, by=1)`
    /// (`:104`).
    fn increment_refused_tool_calls_count<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        by: i64,
    ) -> PortFuture<'a, ()>;
}

/// `ISessionStore` (`contracts/session.py:26`).
pub trait SessionStore: Send + Sync {
    /// `async def create(session)` (`:29`).
    fn create<'a>(&'a self, cx: &CallCx, session: Session) -> PortFuture<'a, ()>;
    /// `async def get(session_id, tenant_id) -> Session` (`:33`).
    fn get<'a>(&'a self, cx: &CallCx, session_id: &str, tenant_id: &str)
    -> PortFuture<'a, Session>;
    /// `async def append_message(session_id, tenant_id, message)` (`:37`).
    fn append_message<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
        message: Message,
    ) -> PortFuture<'a, ()>;
    /// `async def list_messages(session_id, tenant_id, *, since=None,
    /// limit=200)` (`:41`); `since` is a timezone-aware instant.
    fn list_messages<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
        since: Option<crate::contracts::types::Timestamp>,
        limit: i64,
    ) -> PortFuture<'a, Vec<Message>>;
}

/// `ITodoStorage` (`contracts/todo.py:19`).
pub trait TodoStorage: Send + Sync {
    /// `async def read(session_id, tenant_id)` (`:22`).
    fn read<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
    ) -> PortFuture<'a, Vec<Todo>>;
    /// `async def write(session_id, tenant_id, todos)` (`:26`).
    fn write<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
        todos: Vec<Todo>,
    ) -> PortFuture<'a, ()>;
}

/// `ISearchIndex` (`contracts/search.py:41`).
pub trait SearchIndex: Send + Sync {
    /// `async def index(doc)` (`:44`).
    fn index<'a>(&'a self, cx: &CallCx, doc: IndexDoc) -> PortFuture<'a, ()>;
    /// `async def search(query, tenant_id, *, filters=None, limit=20)`
    /// (`:48`).
    fn search<'a>(
        &'a self,
        cx: &CallCx,
        query: &str,
        tenant_id: &str,
        filters: Option<Map<String, Value>>,
        limit: i64,
    ) -> PortFuture<'a, Vec<Hit>>;
    /// `async def delete(doc_id, tenant_id) -> bool` (`:59`).
    fn delete<'a>(&'a self, cx: &CallCx, doc_id: &str, tenant_id: &str) -> PortFuture<'a, bool>;
}

/// The arguments of `IMemory.write` (`contracts/memory.py:449`) and
/// `IProvenanceMemory.write` (`:703`, which adds `provenance`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct MemoryWrite {
    /// The tenant the memory is for.
    pub tenant_id: String,
    /// The scope to file it under.
    pub scope: MemoryScope,
    /// The key within the scope.
    pub scope_key: String,
    /// The memory's text.
    pub text: String,
    /// `"fact"` by default.
    pub kind: String,
    /// What the caller notes on it.
    pub metadata: Option<Map<String, Value>>,
    /// References of the sources it was learned from.
    pub source_refs: Option<Vec<String>>,
    /// `0.0` by default.
    pub salience: f64,
    /// How similar an existing memory must be to be merged into rather than added beside; `None` is
    /// the store's default.
    pub similarity_threshold: Option<f64>,
    /// At most this many memories in the scope; `None` is the store's default.
    pub max_records_per_scope: Option<i64>,
    /// The version the caller expects to replace, for an optimistic write.
    pub expected_version: Option<i64>,
    /// Passed only to an `IProvenanceMemory`.
    pub provenance: Option<MemoryProvenance>,
}

impl MemoryWrite {
    /// A write of `text` for the tenant in the scope, every option at the store's default.
    pub fn new(
        tenant_id: impl Into<String>,
        scope: MemoryScope,
        scope_key: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            scope,
            scope_key: scope_key.into(),
            text: text.into(),
            kind: "fact".to_owned(),
            metadata: None,
            source_refs: None,
            salience: 0.0,
            similarity_threshold: None,
            max_records_per_scope: None,
            expected_version: None,
            provenance: None,
        }
    }
}

/// The keyword arguments of `IMemory.recall` (`limit=10`) and
/// `IMemory.search` (`limit=20`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct MemoryQuery {
    /// The scopes to look in; `None` is every scope.
    pub scopes: Option<Vec<MemoryScope>>,
    /// `dict[MemoryScope, str]`, keyed by the scope's value.
    pub scope_keys: Option<BTreeMap<String, String>>,
    /// The kinds to look for; `None` is every kind.
    pub kinds: Option<Vec<String>>,
    /// At most this many results.
    pub limit: i64,
}

/// The default `limit` of `IMemory.recall` (`contracts/memory.py:541`).
pub const MEMORY_RECALL_DEFAULT_LIMIT: i64 = 10;
/// The default `limit` of `IMemory.search` (`contracts/memory.py:594`).
pub const MEMORY_SEARCH_DEFAULT_LIMIT: i64 = 20;

impl MemoryQuery {
    /// A query of every scope and kind, returning at most `limit` results.
    pub fn with_limit(limit: i64) -> Self {
        Self {
            scopes: None,
            scope_keys: None,
            kinds: None,
            limit,
        }
    }
}

/// The keyword arguments of `IMemory.list` (`limit=100, offset=0`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct MemoryListing {
    /// The scope to list; `None` is every scope.
    pub scope: Option<MemoryScope>,
    /// The key within the scope; `None` is every key.
    pub scope_key: Option<String>,
    /// The kinds to list; `None` is every kind.
    pub kinds: Option<Vec<String>>,
    /// At most this many records.
    pub limit: i64,
    /// How many records to skip first.
    pub offset: i64,
}

/// The default `limit` of `IMemory.list` (`contracts/memory.py:666`).
pub const MEMORY_LIST_DEFAULT_LIMIT: i64 = 100;

impl Default for MemoryListing {
    fn default() -> Self {
        Self {
            scope: None,
            scope_key: None,
            kinds: None,
            limit: MEMORY_LIST_DEFAULT_LIMIT,
            offset: 0,
        }
    }
}

/// `IMemory` (`contracts/memory.py:435`); an `IProvenanceMemory` (`:691`)
/// says so with [`accepts_provenance`](Memory::accepts_provenance).
pub trait Memory: Send + Sync {
    /// `async def write(...) -> MemoryWriteResult` (`:449`).
    fn write<'a>(&'a self, cx: &CallCx, write: MemoryWrite) -> PortFuture<'a, MemoryWriteResult>;
    /// `async def recall(tenant_id, query, *, …, limit=10)` (`:541`).
    fn recall<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        query: &str,
        args: MemoryQuery,
    ) -> PortFuture<'a, Vec<MemoryHit>>;
    /// `async def search(tenant_id, query, *, …, limit=20)` (`:594`).
    fn search<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        query: &str,
        args: MemoryQuery,
    ) -> PortFuture<'a, Vec<MemoryHit>>;
    /// `async def get(tenant_id, memory_id)` (`:629`).
    fn get<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        memory_id: &str,
    ) -> PortFuture<'a, MemoryRecord>;
    /// `async def delete(tenant_id, memory_id, *, expected_version=None)`
    /// (`:642`).
    fn delete<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        memory_id: &str,
        expected_version: Option<i64>,
    ) -> PortFuture<'a, bool>;
    /// `async def list(tenant_id, *, scope=None, scope_key=None, kinds=None,
    /// limit=100, offset=0)` (`:666`).
    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        args: MemoryListing,
    ) -> PortFuture<'a, Vec<MemoryRecord>>;
    /// Whether `write` takes `provenance` (`IProvenanceMemory`, `:691`).
    fn accepts_provenance(&self) -> bool {
        false
    }
}

/// `IMemoryWritePolicy` (`contracts/memory.py:851`).
pub trait MemoryWritePolicy: Send + Sync {
    /// `async def review(request) -> MemoryWriteVerdict` (`:866`).
    fn review<'a>(
        &'a self,
        cx: &CallCx,
        request: MemoryWriteRequest,
    ) -> PortFuture<'a, MemoryWriteVerdict>;
}

/// `IMemoryContentScanner` (`contracts/memory.py:908`).
pub trait MemoryContentScanner: Send + Sync {
    /// `scan(text) -> str | None` (`:929`) — sync.
    fn scan(&self, cx: &CallCx, text: &str) -> Result<Option<String>, PortError>;
}

/// The arguments of `IWorkspace.write` (`contracts/workspace.py:536`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct WorkspaceWrite {
    /// The tenant the unit belongs to.
    pub tenant_id: String,
    /// The scope to file it under.
    pub scope: WorkspaceScope,
    /// The key within the scope.
    pub scope_key: String,
    /// The unit's path within the scope.
    pub path: String,
    /// Its content.
    pub content: Vec<u8>,
    /// `None` is `DEFAULT_WORKSPACE_LIFECYCLE` (`scratch`, `:230`).
    pub lifecycle: Option<WorkspaceLifecycle>,
    /// Its media type, when the caller knows it.
    pub content_type: Option<String>,
    /// A short summary for listings and search.
    pub summary: Option<String>,
    /// What the caller notes on it.
    pub metadata: Option<Map<String, Value>>,
    /// References of the sources it was made from.
    pub source_refs: Option<Vec<String>>,
    /// The largest content accepted, in bytes; `None` is the store's default.
    pub max_bytes: Option<i64>,
    /// At most this many units in the scope; `None` is the store's default.
    pub max_units_per_scope: Option<i64>,
    /// At most this many bytes in the scope; `None` is the store's default.
    pub max_scope_bytes: Option<i64>,
    /// How much of the content is indexed for search, in bytes; `None` is the store's default.
    pub searchable_text_max_bytes: Option<i64>,
    /// The version the caller expects to replace, for an optimistic write.
    pub expected_version: Option<i64>,
}

/// The keyword arguments of `IWorkspace.search` (`limit=20`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct WorkspaceQuery {
    /// The scopes to search; `None` is every scope.
    pub scopes: Option<Vec<WorkspaceScope>>,
    /// `dict[WorkspaceScope, str]`, keyed by the scope's value.
    pub scope_keys: Option<BTreeMap<String, String>>,
    /// The lifecycles to search (scratch, durable, ...); `None` is every one.
    pub lifecycles: Option<Vec<WorkspaceLifecycle>>,
    /// At most this many results.
    pub limit: i64,
}

/// The default `limit` of `IWorkspace.search` (`contracts/workspace.py:673`).
pub const WORKSPACE_SEARCH_DEFAULT_LIMIT: i64 = 20;
/// The default `limit` of `IWorkspace.list` (`contracts/workspace.py:724`).
pub const WORKSPACE_LIST_DEFAULT_LIMIT: i64 = 100;

impl Default for WorkspaceQuery {
    fn default() -> Self {
        Self {
            scopes: None,
            scope_keys: None,
            lifecycles: None,
            limit: WORKSPACE_SEARCH_DEFAULT_LIMIT,
        }
    }
}

/// `IWorkspace` (`contracts/workspace.py:522`).
pub trait Workspace: Send + Sync {
    /// `async def write(...) -> WorkspaceWriteOutcome` (`:536`).
    fn write<'a>(
        &'a self,
        cx: &CallCx,
        write: WorkspaceWrite,
    ) -> PortFuture<'a, WorkspaceWriteOutcome>;
    /// `async def read(tenant_id, scope, scope_key, path)` (`:649`).
    fn read<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        path: &str,
    ) -> PortFuture<'a, WorkspaceUnit>;
    /// `async def search(tenant_id, query, *, scopes=None, scope_keys=None,
    /// lifecycles=None, limit=20)` (`:673`).
    fn search<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        query: &str,
        args: WorkspaceQuery,
    ) -> PortFuture<'a, Vec<WorkspaceHit>>;
    /// `async def list(tenant_id, scope, scope_key, *, lifecycles=None,
    /// limit=100, offset=0)` (`:724`).
    #[allow(clippy::too_many_arguments)]
    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        lifecycles: Option<Vec<WorkspaceLifecycle>>,
        limit: i64,
        offset: i64,
    ) -> PortFuture<'a, Vec<WorkspaceUnit>>;
    /// `async def delete(tenant_id, scope, scope_key, path, *,
    /// expected_version=None) -> bool` (`:748`).
    #[allow(clippy::too_many_arguments)]
    fn delete<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        path: &str,
        expected_version: Option<i64>,
    ) -> PortFuture<'a, bool>;
    /// `async def clear_scope(tenant_id, scope, scope_key, *,
    /// lifecycles=None) -> int` (`:775`).
    fn clear_scope<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        lifecycles: Option<Vec<WorkspaceLifecycle>>,
    ) -> PortFuture<'a, i64>;
}

/// `IAgentDispatch` (`contracts/agent_dispatch.py:94`).
pub trait AgentDispatch: Send + Sync {
    /// `async def list_subagents(tenant_id)` (`:97`).
    fn list_subagents<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
    ) -> PortFuture<'a, Vec<SubagentDef>>;
    /// `async def get(tenant_id, subagent_id) -> SubagentDef` (`:101`).
    fn get<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        subagent_id: &str,
    ) -> PortFuture<'a, SubagentDef>;
    /// `async def dispatch(task) -> SubagentHandle` (`:105`).
    fn dispatch<'a>(&'a self, cx: &CallCx, task: SubagentTask) -> PortFuture<'a, SubagentHandle>;
}

/// `RuntimeConstantsProvider` (`contracts/runtime_constants.py:3779`) and
/// `ICoreConstantsProvider` (`contracts/config.py:445`): the same one method.
pub trait ConstantsProvider: Send + Sync {
    /// `async def get(tenant_id) -> LoopConstants` (`runtime_constants.py:3786`,
    /// `config.py:453`).
    fn get<'a>(&'a self, cx: &CallCx, tenant_id: &str) -> PortFuture<'a, SharedLoopConstants>;
}
