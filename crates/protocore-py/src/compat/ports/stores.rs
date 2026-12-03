// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host stores: skills, blobs, runs, sessions, todos, search, memory,
//! workspace, subagent dispatch, runtime constants.

use protocore::ports::contract::{
    BlobMetadata, Hit, IndexDoc, MemoryHit, MemoryRecord, MemoryWriteRequest, MemoryWriteResult,
    MemoryWriteVerdict, Message, Run, RunStatus, Session, SharedLoopConstants, SkillBundle,
    SkillFileRef, SkillIndexEntry, SkillManifest, SkillUpsertInput, SubagentDef, SubagentHandle,
    SubagentTask, Todo, WorkspaceHit, WorkspaceLifecycle, WorkspaceScope, WorkspaceUnit,
    WorkspaceWriteOutcome,
};
use protocore::ports::drive::{CallCx, PortStream};
use protocore::ports::stores::{
    AgentDispatch, BlobStore, ConstantsProvider, Memory, MemoryContentScanner, MemoryListing,
    MemoryQuery, MemoryWrite, MemoryWritePolicy, RunRefusedCallCounter, RunStore,
    RunToolErrorCounter, SearchIndex, SessionStore, SkillStore, TodoStorage, Workspace,
    WorkspaceQuery, WorkspaceWrite,
};
use protocore::ports::{PortError, PortFuture};
use pyo3::prelude::*;
use serde_json::{Map, Value};

use crate::compat::convert::{Args, EnumKeyed};
use crate::compat::host::{HostObj, Shape, shape};
use crate::compat::stream::{HostStream, read_value};

fn s(v: &str) -> String {
    v.to_owned()
}

// ------------------------------------------------------------------ skills

const SK_LIST: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "list",
    Async,
    ["account_id"],
    []
);
const SK_LOAD: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "load",
    Async,
    ["account_id", "skill_id"],
    []
);
const SK_UPSERT: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "upsert",
    Async,
    ["account_id", "manifest", "body"],
    []
);
const SK_CREATE: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "create",
    Async,
    ["account_id", "payload"],
    []
);
const SK_UPDATE: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "update",
    Async,
    ["account_id", "skill_id", "payload"],
    []
);
const SK_DELETE: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "delete",
    Async,
    ["account_id", "skill_id"],
    []
);
const SK_SET_ENABLED: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "set_enabled",
    Async,
    ["account_id", "skill_id"],
    ["enabled"]
);
const SK_LIST_SUBSET: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "list_subset",
    Async,
    ["account_id", "names"],
    []
);
const SK_LIST_ENABLED_SUBSET: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "list_enabled_subset",
    Async,
    ["account_id", "names"],
    []
);
const SK_LIST_FILES: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "list_files",
    Async,
    ["account_id", "skill_id"],
    []
);
const SK_LOAD_FILE: Shape = shape!(
    "protocore.contracts.skills.ISkillStore",
    "load_file",
    Async,
    ["account_id", "skill_id", "path"],
    []
);

/// `ISkillStore` of the host.
pub(crate) struct PySkillStore(pub(crate) HostObj);

impl SkillStore for PySkillStore {
    fn list<'a>(&'a self, cx: &CallCx, account_id: &str) -> PortFuture<'a, Vec<SkillIndexEntry>> {
        self.0
            .call_async(cx, &SK_LIST, Args::new().pos(s(account_id)))
    }
    fn load<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
    ) -> PortFuture<'a, SkillBundle> {
        self.0.call_async(
            cx,
            &SK_LOAD,
            Args::new().pos(s(account_id)).pos(s(skill_id)),
        )
    }
    fn upsert<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        manifest: SkillManifest,
        body: String,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &SK_UPSERT,
            Args::new().pos(s(account_id)).pos(manifest).pos(body),
        )
    }
    fn create<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        payload: SkillUpsertInput,
    ) -> PortFuture<'a, SkillIndexEntry> {
        self.0
            .call_async(cx, &SK_CREATE, Args::new().pos(s(account_id)).pos(payload))
    }
    fn update<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
        payload: SkillUpsertInput,
    ) -> PortFuture<'a, SkillIndexEntry> {
        self.0.call_async(
            cx,
            &SK_UPDATE,
            Args::new().pos(s(account_id)).pos(s(skill_id)).pos(payload),
        )
    }
    fn delete<'a>(&'a self, cx: &CallCx, account_id: &str, skill_id: &str) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &SK_DELETE,
            Args::new().pos(s(account_id)).pos(s(skill_id)),
        )
    }
    fn set_enabled<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
        enabled: bool,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &SK_SET_ENABLED,
            Args::new()
                .pos(s(account_id))
                .pos(s(skill_id))
                .kw("enabled", enabled),
        )
    }
    fn list_subset<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        names: Vec<String>,
    ) -> PortFuture<'a, Vec<SkillIndexEntry>> {
        self.0.call_async(
            cx,
            &SK_LIST_SUBSET,
            Args::new().pos(s(account_id)).pos(names),
        )
    }
    fn list_enabled_subset<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        names: Vec<String>,
    ) -> PortFuture<'a, Vec<SkillIndexEntry>> {
        self.0.call_async(
            cx,
            &SK_LIST_ENABLED_SUBSET,
            Args::new().pos(s(account_id)).pos(names),
        )
    }
    fn list_files<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
    ) -> PortFuture<'a, Vec<SkillFileRef>> {
        self.0.call_async(
            cx,
            &SK_LIST_FILES,
            Args::new().pos(s(account_id)).pos(s(skill_id)),
        )
    }
    fn load_file<'a>(
        &'a self,
        cx: &CallCx,
        account_id: &str,
        skill_id: &str,
        path: &str,
    ) -> PortFuture<'a, Option<Vec<u8>>> {
        self.0.call_async(
            cx,
            &SK_LOAD_FILE,
            Args::new().pos(s(account_id)).pos(s(skill_id)).pos(s(path)),
        )
    }
}

// ------------------------------------------------------------------- blobs

/// `put(tenant_id=, content=, content_type=, metadata=)`: how the
/// reference's compaction and entry cap call it.
const BL_PUT: Shape = shape!(
    "protocore.contracts.blob.IBlobStore",
    "put",
    Async,
    [],
    ["tenant_id", "content", "content_type", "metadata"]
);
/// `put(tenant_id, content, content_type=, metadata=)`: how the reference's
/// dispatcher stores a tool's image (`tool_dispatch.py:2301`).
const BL_PUT_POSITIONAL: Shape = shape!(
    "protocore.contracts.blob.IBlobStore",
    "put",
    Async,
    ["tenant_id", "content"],
    ["content_type", "metadata"]
);
const BL_GET: Shape = shape!(
    "protocore.contracts.blob.IBlobStore",
    "get",
    Async,
    ["tenant_id", "ref"],
    []
);
const BL_GET_STREAM: Shape = shape!(
    "protocore.contracts.blob.IBlobStore",
    "get_stream",
    Iter,
    ["tenant_id", "ref"],
    []
);
const BL_HEAD: Shape = shape!(
    "protocore.contracts.blob.IBlobStore",
    "head",
    Async,
    ["tenant_id", "ref"],
    []
);
const BL_EXISTS: Shape = shape!(
    "protocore.contracts.blob.IBlobStore",
    "exists",
    Async,
    ["tenant_id", "ref"],
    []
);
const BL_DELETE: Shape = shape!(
    "protocore.contracts.blob.IBlobStore",
    "delete",
    Async,
    ["tenant_id", "ref"],
    []
);
const BL_LIST_PREFIX: Shape = shape!(
    "protocore.contracts.blob.IBlobStore",
    "list_prefix",
    Async,
    ["tenant_id", "prefix"],
    ["limit"]
);

/// `IBlobStore` of the host.
pub(crate) struct PyBlobStore(pub(crate) HostObj);

impl BlobStore for PyBlobStore {
    fn put<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> PortFuture<'a, BlobMetadata> {
        self.0.call_async(
            cx,
            &BL_PUT,
            Args::new()
                .kw("tenant_id", s(tenant_id))
                .kw("content", content)
                .kw("content_type", s(content_type))
                .kw_opt("metadata", metadata),
        )
    }

    fn put_positional<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<Map<String, Value>>,
    ) -> PortFuture<'a, BlobMetadata> {
        self.0.call_async(
            cx,
            &BL_PUT_POSITIONAL,
            Args::new()
                .pos(s(tenant_id))
                .pos(content)
                .kw("content_type", s(content_type))
                .kw_opt("metadata", metadata),
        )
    }
    fn get<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, Vec<u8>> {
        self.0
            .call_async(cx, &BL_GET, Args::new().pos(s(tenant_id)).pos(s(reference)))
    }
    fn get_stream(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> Result<Box<dyn PortStream<Vec<u8>>>, PortError> {
        let stream: HostStream<Vec<u8>> = self.0.call_sync(
            cx,
            &BL_GET_STREAM,
            Args::new().pos(s(tenant_id)).pos(s(reference)),
        )?;
        Ok(Box::new(stream))
    }
    fn head<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        reference: &str,
    ) -> PortFuture<'a, BlobMetadata> {
        self.0.call_async(
            cx,
            &BL_HEAD,
            Args::new().pos(s(tenant_id)).pos(s(reference)),
        )
    }
    fn exists<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, bool> {
        self.0.call_async(
            cx,
            &BL_EXISTS,
            Args::new().pos(s(tenant_id)).pos(s(reference)),
        )
    }
    fn delete<'a>(&'a self, cx: &CallCx, tenant_id: &str, reference: &str) -> PortFuture<'a, bool> {
        self.0.call_async(
            cx,
            &BL_DELETE,
            Args::new().pos(s(tenant_id)).pos(s(reference)),
        )
    }
    fn list_prefix<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        prefix: &str,
        limit: i64,
    ) -> PortFuture<'a, Vec<BlobMetadata>> {
        self.0.call_async(
            cx,
            &BL_LIST_PREFIX,
            Args::new()
                .pos(s(tenant_id))
                .pos(s(prefix))
                .kw("limit", limit),
        )
    }
}

impl crate::compat::convert::FromHost for HostStream<Vec<u8>> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        HostStream::new(value, read_value::<Vec<u8>>)
    }
}

// -------------------------------------------------------------------- runs

const RN_CREATE: Shape = shape!(
    "protocore.contracts.run.IRunStore",
    "create",
    Async,
    ["run"],
    []
);
const RN_GET: Shape = shape!(
    "protocore.contracts.run.IRunStore",
    "get",
    Async,
    ["run_id", "tenant_id"],
    []
);
const RN_UPDATE_STATUS: Shape = shape!(
    "protocore.contracts.run.IRunStore",
    "update_status",
    Async,
    ["run_id", "tenant_id", "status"],
    []
);
const RN_LIST: Shape = shape!(
    "protocore.contracts.run.IRunStore",
    "list",
    Async,
    ["tenant_id"],
    ["filters", "limit"]
);
const RN_FLUSH_TERMINAL: Shape = shape!(
    "protocore.contracts.run.IRunStore",
    "flush_terminal",
    Async,
    ["run_id", "tenant_id", "detail_blob_ref"],
    []
);
const RN_INCREMENT: Shape = shape!(
    "protocore.contracts.run.IRunToolErrorCounter",
    "increment_tool_errors_count",
    Async,
    ["run_id", "by"],
    []
);

const RN_INCREMENT_REFUSED: Shape = shape!(
    "protocore.contracts.run.IRunRefusedCallCounter",
    "increment_refused_tool_calls_count",
    Async,
    ["run_id", "by"],
    []
);

/// `IRunStore` of the host.
pub(crate) struct PyRunStore(pub(crate) HostObj);

impl RunStore for PyRunStore {
    fn create<'a>(&'a self, cx: &CallCx, run: Run) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &RN_CREATE, Args::new().pos(run))
    }
    fn get<'a>(&'a self, cx: &CallCx, run_id: &str, tenant_id: &str) -> PortFuture<'a, Run> {
        self.0
            .call_async(cx, &RN_GET, Args::new().pos(s(run_id)).pos(s(tenant_id)))
    }
    fn update_status<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        status: RunStatus,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &RN_UPDATE_STATUS,
            Args::new().pos(s(run_id)).pos(s(tenant_id)).pos(status),
        )
    }
    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        filters: Option<Map<String, Value>>,
        limit: i64,
    ) -> PortFuture<'a, Vec<Run>> {
        self.0.call_async(
            cx,
            &RN_LIST,
            Args::new()
                .pos(s(tenant_id))
                .kw_opt("filters", filters)
                .kw("limit", limit),
        )
    }
    fn flush_terminal<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        tenant_id: &str,
        detail_blob_ref: &str,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &RN_FLUSH_TERMINAL,
            Args::new()
                .pos(s(run_id))
                .pos(s(tenant_id))
                .pos(s(detail_blob_ref)),
        )
    }
}

/// `IRunToolErrorCounter` of the host.
pub(crate) struct PyRunToolErrorCounter(pub(crate) HostObj);

impl RunToolErrorCounter for PyRunToolErrorCounter {
    fn increment_tool_errors_count<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        by: i64,
    ) -> PortFuture<'a, ()> {
        self.0
            .call_async(cx, &RN_INCREMENT, Args::new().pos(s(run_id)).pos(by))
    }
}

/// `IRunRefusedCallCounter` of the host.
pub(crate) struct PyRunRefusedCallCounter(pub(crate) HostObj);

impl RunRefusedCallCounter for PyRunRefusedCallCounter {
    fn increment_refused_tool_calls_count<'a>(
        &'a self,
        cx: &CallCx,
        run_id: &str,
        by: i64,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &RN_INCREMENT_REFUSED,
            Args::new().pos(s(run_id)).pos(by),
        )
    }
}

// ---------------------------------------------------------------- sessions

const SE_CREATE: Shape = shape!(
    "protocore.contracts.session.ISessionStore",
    "create",
    Async,
    ["session"],
    []
);
const SE_GET: Shape = shape!(
    "protocore.contracts.session.ISessionStore",
    "get",
    Async,
    ["session_id", "tenant_id"],
    []
);
const SE_APPEND: Shape = shape!(
    "protocore.contracts.session.ISessionStore",
    "append_message",
    Async,
    ["session_id", "tenant_id", "message"],
    []
);
const SE_LIST: Shape = shape!(
    "protocore.contracts.session.ISessionStore",
    "list_messages",
    Async,
    ["session_id", "tenant_id"],
    ["since", "limit"]
);

/// `ISessionStore` of the host.
pub(crate) struct PySessionStore(pub(crate) HostObj);

impl SessionStore for PySessionStore {
    fn create<'a>(&'a self, cx: &CallCx, session: Session) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &SE_CREATE, Args::new().pos(session))
    }
    fn get<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
    ) -> PortFuture<'a, Session> {
        self.0.call_async(
            cx,
            &SE_GET,
            Args::new().pos(s(session_id)).pos(s(tenant_id)),
        )
    }
    fn append_message<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
        message: Message,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &SE_APPEND,
            Args::new()
                .pos(s(session_id))
                .pos(s(tenant_id))
                .pos(message),
        )
    }
    fn list_messages<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
        since: Option<protocore::contracts::types::Timestamp>,
        limit: i64,
    ) -> PortFuture<'a, Vec<Message>> {
        self.0.call_async(
            cx,
            &SE_LIST,
            Args::new()
                .pos(s(session_id))
                .pos(s(tenant_id))
                .kw_opt("since", since)
                .kw("limit", limit),
        )
    }
}

// ------------------------------------------------------------------- todos

const TD_READ: Shape = shape!(
    "protocore.contracts.todo.ITodoStorage",
    "read",
    Async,
    ["session_id", "tenant_id"],
    []
);
const TD_WRITE: Shape = shape!(
    "protocore.contracts.todo.ITodoStorage",
    "write",
    Async,
    ["session_id", "tenant_id", "todos"],
    []
);

/// `ITodoStorage` of the host.
pub(crate) struct PyTodoStorage(pub(crate) HostObj);

impl TodoStorage for PyTodoStorage {
    fn read<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
    ) -> PortFuture<'a, Vec<Todo>> {
        self.0.call_async(
            cx,
            &TD_READ,
            Args::new().pos(s(session_id)).pos(s(tenant_id)),
        )
    }
    fn write<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
        tenant_id: &str,
        todos: Vec<Todo>,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &TD_WRITE,
            Args::new().pos(s(session_id)).pos(s(tenant_id)).pos(todos),
        )
    }
}

// ------------------------------------------------------------------ search

const SI_INDEX: Shape = shape!(
    "protocore.contracts.search.ISearchIndex",
    "index",
    Async,
    ["doc"],
    []
);
const SI_SEARCH: Shape = shape!(
    "protocore.contracts.search.ISearchIndex",
    "search",
    Async,
    ["query", "tenant_id"],
    ["filters", "limit"]
);
const SI_DELETE: Shape = shape!(
    "protocore.contracts.search.ISearchIndex",
    "delete",
    Async,
    ["doc_id", "tenant_id"],
    []
);

/// `ISearchIndex` of the host.
pub(crate) struct PySearchIndex(pub(crate) HostObj);

impl SearchIndex for PySearchIndex {
    fn index<'a>(&'a self, cx: &CallCx, doc: IndexDoc) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &SI_INDEX, Args::new().pos(doc))
    }
    fn search<'a>(
        &'a self,
        cx: &CallCx,
        query: &str,
        tenant_id: &str,
        filters: Option<Map<String, Value>>,
        limit: i64,
    ) -> PortFuture<'a, Vec<Hit>> {
        self.0.call_async(
            cx,
            &SI_SEARCH,
            Args::new()
                .pos(s(query))
                .pos(s(tenant_id))
                .kw_opt("filters", filters)
                .kw("limit", limit),
        )
    }
    fn delete<'a>(&'a self, cx: &CallCx, doc_id: &str, tenant_id: &str) -> PortFuture<'a, bool> {
        self.0
            .call_async(cx, &SI_DELETE, Args::new().pos(s(doc_id)).pos(s(tenant_id)))
    }
}

// ------------------------------------------------------------------ memory

const ME_WRITE: Shape = shape!(
    "protocore.contracts.memory.IMemory",
    "write",
    Async,
    ["tenant_id", "scope", "scope_key", "text"],
    [
        "kind",
        "metadata",
        "source_refs",
        "salience",
        "similarity_threshold",
        "max_records_per_scope",
        "expected_version"
    ]
);
const ME_WRITE_PROVENANCE: Shape = shape!(
    "protocore.contracts.memory.IProvenanceMemory",
    "write",
    Async,
    ["tenant_id", "scope", "scope_key", "text"],
    [
        "kind",
        "metadata",
        "source_refs",
        "salience",
        "similarity_threshold",
        "max_records_per_scope",
        "expected_version",
        "provenance"
    ]
);
const ME_RECALL: Shape = shape!(
    "protocore.contracts.memory.IMemory",
    "recall",
    Async,
    ["tenant_id", "query"],
    ["scopes", "scope_keys", "kinds", "limit"]
);
const ME_SEARCH: Shape = shape!(
    "protocore.contracts.memory.IMemory",
    "search",
    Async,
    ["tenant_id", "query"],
    ["scopes", "scope_keys", "kinds", "limit"]
);
const ME_GET: Shape = shape!(
    "protocore.contracts.memory.IMemory",
    "get",
    Async,
    ["tenant_id", "memory_id"],
    []
);
const ME_DELETE: Shape = shape!(
    "protocore.contracts.memory.IMemory",
    "delete",
    Async,
    ["tenant_id", "memory_id"],
    ["expected_version"]
);
const ME_LIST: Shape = shape!(
    "protocore.contracts.memory.IMemory",
    "list",
    Async,
    ["tenant_id"],
    ["scope", "scope_key", "kinds", "limit", "offset"]
);
const MP_REVIEW: Shape = shape!(
    "protocore.contracts.memory.IMemoryWritePolicy",
    "review",
    Async,
    ["request"],
    []
);
const MS_SCAN: Shape = shape!(
    "protocore.contracts.memory.IMemoryContentScanner",
    "scan",
    Sync,
    ["text"],
    []
);

const MEMORY_SCOPE: &str = "protocore.contracts.memory.MemoryScope";
const WORKSPACE_SCOPE: &str = "protocore.contracts.workspace.WorkspaceScope";

/// `IMemory` of the host; an `IProvenanceMemory` when its `write` takes
/// `provenance` (the reference asks `isinstance(memory, IProvenanceMemory)`,
/// a runtime-checkable Protocol that only looks for the method names, so
/// the binding reads the signature instead - [`accepts_provenance`]).
pub(crate) struct PyMemory {
    pub(crate) host: HostObj,
    pub(crate) provenance: bool,
}

/// Whether `obj.write` takes a `provenance` keyword (or `**kwargs`).
pub(crate) fn accepts_provenance(obj: &Bound<'_, PyAny>) -> bool {
    let py = obj.py();
    let Ok(write) = obj.getattr("write") else {
        return false;
    };
    let Ok(sig) = py
        .import("inspect")
        .and_then(|m| m.call_method1("signature", (write,)))
    else {
        return false;
    };
    let Ok(params) = sig.getattr("parameters") else {
        return false;
    };
    if params.contains("provenance").unwrap_or(false) {
        return true;
    }
    let Ok(values) = params.call_method0("values") else {
        return false;
    };
    let Ok(iter) = values.try_iter() else {
        return false;
    };
    for p in iter.flatten() {
        if let Ok(kind) = p.getattr("kind").and_then(|k| k.getattr("name"))
            && kind.extract::<String>().is_ok_and(|k| k == "VAR_KEYWORD")
        {
            return true;
        }
    }
    false
}

fn memory_query(args: Args, q: MemoryQuery) -> Args {
    args.kw_opt("scopes", q.scopes)
        .kw_opt(
            "scope_keys",
            q.scope_keys.map(|m| EnumKeyed(MEMORY_SCOPE, m)),
        )
        .kw_opt("kinds", q.kinds)
        .kw("limit", q.limit)
}

impl Memory for PyMemory {
    fn write<'a>(&'a self, cx: &CallCx, w: MemoryWrite) -> PortFuture<'a, MemoryWriteResult> {
        let mut args = Args::new()
            .pos(w.tenant_id)
            .pos(w.scope)
            .pos(w.scope_key)
            .pos(w.text)
            .kw("kind", w.kind)
            .kw_opt("metadata", w.metadata)
            .kw_opt("source_refs", w.source_refs)
            .kw("salience", w.salience)
            .kw_opt("similarity_threshold", w.similarity_threshold)
            .kw_opt("max_records_per_scope", w.max_records_per_scope)
            .kw_opt("expected_version", w.expected_version);
        if self.provenance {
            args = args.kw_opt("provenance", w.provenance);
            return self.host.call_async(cx, &ME_WRITE_PROVENANCE, args);
        }
        self.host.call_async(cx, &ME_WRITE, args)
    }
    fn recall<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        query: &str,
        args: MemoryQuery,
    ) -> PortFuture<'a, Vec<MemoryHit>> {
        let a = memory_query(Args::new().pos(s(tenant_id)).pos(s(query)), args);
        self.host.call_async(cx, &ME_RECALL, a)
    }
    fn search<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        query: &str,
        args: MemoryQuery,
    ) -> PortFuture<'a, Vec<MemoryHit>> {
        let a = memory_query(Args::new().pos(s(tenant_id)).pos(s(query)), args);
        self.host.call_async(cx, &ME_SEARCH, a)
    }
    fn get<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        memory_id: &str,
    ) -> PortFuture<'a, MemoryRecord> {
        self.host
            .call_async(cx, &ME_GET, Args::new().pos(s(tenant_id)).pos(s(memory_id)))
    }
    fn delete<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        memory_id: &str,
        expected_version: Option<i64>,
    ) -> PortFuture<'a, bool> {
        self.host.call_async(
            cx,
            &ME_DELETE,
            Args::new()
                .pos(s(tenant_id))
                .pos(s(memory_id))
                .kw_opt("expected_version", expected_version),
        )
    }
    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        args: MemoryListing,
    ) -> PortFuture<'a, Vec<MemoryRecord>> {
        self.host.call_async(
            cx,
            &ME_LIST,
            Args::new()
                .pos(s(tenant_id))
                .kw_opt("scope", args.scope)
                .kw_opt("scope_key", args.scope_key)
                .kw_opt("kinds", args.kinds)
                .kw("limit", args.limit)
                .kw("offset", args.offset),
        )
    }
    fn accepts_provenance(&self) -> bool {
        self.provenance
    }
}

/// `IMemoryWritePolicy` of the host.
pub(crate) struct PyMemoryWritePolicy(pub(crate) HostObj);

impl MemoryWritePolicy for PyMemoryWritePolicy {
    fn review<'a>(
        &'a self,
        cx: &CallCx,
        request: MemoryWriteRequest,
    ) -> PortFuture<'a, MemoryWriteVerdict> {
        self.0.call_async(cx, &MP_REVIEW, Args::new().pos(request))
    }
}

/// `IMemoryContentScanner` of the host.
pub(crate) struct PyMemoryContentScanner(pub(crate) HostObj);

impl MemoryContentScanner for PyMemoryContentScanner {
    fn scan(&self, cx: &CallCx, text: &str) -> Result<Option<String>, PortError> {
        self.0.call_sync(cx, &MS_SCAN, Args::new().pos(s(text)))
    }
}

// --------------------------------------------------------------- workspace

const WS_WRITE: Shape = shape!(
    "protocore.contracts.workspace.IWorkspace",
    "write",
    Async,
    ["tenant_id", "scope", "scope_key", "path", "content"],
    [
        "lifecycle",
        "content_type",
        "summary",
        "metadata",
        "source_refs",
        "max_bytes",
        "max_units_per_scope",
        "max_scope_bytes",
        "searchable_text_max_bytes",
        "expected_version"
    ]
);
const WS_READ: Shape = shape!(
    "protocore.contracts.workspace.IWorkspace",
    "read",
    Async,
    ["tenant_id", "scope", "scope_key", "path"],
    []
);
const WS_SEARCH: Shape = shape!(
    "protocore.contracts.workspace.IWorkspace",
    "search",
    Async,
    ["tenant_id", "query"],
    ["scopes", "scope_keys", "lifecycles", "limit"]
);
const WS_LIST: Shape = shape!(
    "protocore.contracts.workspace.IWorkspace",
    "list",
    Async,
    ["tenant_id", "scope", "scope_key"],
    ["lifecycles", "limit", "offset"]
);
const WS_DELETE: Shape = shape!(
    "protocore.contracts.workspace.IWorkspace",
    "delete",
    Async,
    ["tenant_id", "scope", "scope_key", "path"],
    ["expected_version"]
);
const WS_CLEAR: Shape = shape!(
    "protocore.contracts.workspace.IWorkspace",
    "clear_scope",
    Async,
    ["tenant_id", "scope", "scope_key"],
    ["lifecycles"]
);

/// `IWorkspace` of the host.
pub(crate) struct PyWorkspace(pub(crate) HostObj);

impl Workspace for PyWorkspace {
    fn write<'a>(
        &'a self,
        cx: &CallCx,
        w: WorkspaceWrite,
    ) -> PortFuture<'a, WorkspaceWriteOutcome> {
        let args = Args::new()
            .pos(w.tenant_id)
            .pos(w.scope)
            .pos(w.scope_key)
            .pos(w.path)
            .pos(w.content)
            .kw_opt("lifecycle", w.lifecycle)
            .kw_opt("content_type", w.content_type)
            .kw_opt("summary", w.summary)
            .kw_opt("metadata", w.metadata)
            .kw_opt("source_refs", w.source_refs)
            .kw_opt("max_bytes", w.max_bytes)
            .kw_opt("max_units_per_scope", w.max_units_per_scope)
            .kw_opt("max_scope_bytes", w.max_scope_bytes)
            .kw_opt("searchable_text_max_bytes", w.searchable_text_max_bytes)
            .kw_opt("expected_version", w.expected_version);
        self.0.call_async(cx, &WS_WRITE, args)
    }
    fn read<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        path: &str,
    ) -> PortFuture<'a, WorkspaceUnit> {
        self.0.call_async(
            cx,
            &WS_READ,
            Args::new()
                .pos(s(tenant_id))
                .pos(scope)
                .pos(s(scope_key))
                .pos(s(path)),
        )
    }
    fn search<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        query: &str,
        args: WorkspaceQuery,
    ) -> PortFuture<'a, Vec<WorkspaceHit>> {
        self.0.call_async(
            cx,
            &WS_SEARCH,
            Args::new()
                .pos(s(tenant_id))
                .pos(s(query))
                .kw_opt("scopes", args.scopes)
                .kw_opt(
                    "scope_keys",
                    args.scope_keys.map(|m| EnumKeyed(WORKSPACE_SCOPE, m)),
                )
                .kw_opt("lifecycles", args.lifecycles)
                .kw("limit", args.limit),
        )
    }
    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        lifecycles: Option<Vec<WorkspaceLifecycle>>,
        limit: i64,
        offset: i64,
    ) -> PortFuture<'a, Vec<WorkspaceUnit>> {
        self.0.call_async(
            cx,
            &WS_LIST,
            Args::new()
                .pos(s(tenant_id))
                .pos(scope)
                .pos(s(scope_key))
                .kw_opt("lifecycles", lifecycles)
                .kw("limit", limit)
                .kw("offset", offset),
        )
    }
    fn delete<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        path: &str,
        expected_version: Option<i64>,
    ) -> PortFuture<'a, bool> {
        self.0.call_async(
            cx,
            &WS_DELETE,
            Args::new()
                .pos(s(tenant_id))
                .pos(scope)
                .pos(s(scope_key))
                .pos(s(path))
                .kw_opt("expected_version", expected_version),
        )
    }
    fn clear_scope<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        scope: WorkspaceScope,
        scope_key: &str,
        lifecycles: Option<Vec<WorkspaceLifecycle>>,
    ) -> PortFuture<'a, i64> {
        self.0.call_async(
            cx,
            &WS_CLEAR,
            Args::new()
                .pos(s(tenant_id))
                .pos(scope)
                .pos(s(scope_key))
                .kw_opt("lifecycles", lifecycles),
        )
    }
}

// ---------------------------------------------------------- agent dispatch

const AD_LIST: Shape = shape!(
    "protocore.contracts.agent_dispatch.IAgentDispatch",
    "list_subagents",
    Async,
    ["tenant_id"],
    []
);
const AD_GET: Shape = shape!(
    "protocore.contracts.agent_dispatch.IAgentDispatch",
    "get",
    Async,
    ["tenant_id", "subagent_id"],
    []
);
const AD_DISPATCH: Shape = shape!(
    "protocore.contracts.agent_dispatch.IAgentDispatch",
    "dispatch",
    Async,
    ["task"],
    []
);

/// `IAgentDispatch` of the host.
pub(crate) struct PyAgentDispatch(pub(crate) HostObj);

impl AgentDispatch for PyAgentDispatch {
    fn list_subagents<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
    ) -> PortFuture<'a, Vec<SubagentDef>> {
        self.0
            .call_async(cx, &AD_LIST, Args::new().pos(s(tenant_id)))
    }
    fn get<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        subagent_id: &str,
    ) -> PortFuture<'a, SubagentDef> {
        self.0.call_async(
            cx,
            &AD_GET,
            Args::new().pos(s(tenant_id)).pos(s(subagent_id)),
        )
    }
    fn dispatch<'a>(&'a self, cx: &CallCx, task: SubagentTask) -> PortFuture<'a, SubagentHandle> {
        self.0.call_async(cx, &AD_DISPATCH, Args::new().pos(task))
    }
}

// --------------------------------------------------------------- constants

const RC_GET: Shape = shape!(
    "protocore.contracts.runtime_constants.RuntimeConstantsProvider",
    "get",
    Async,
    ["tenant_id"],
    []
);

/// `RuntimeConstantsProvider` / `ICoreConstantsProvider` of the host.
pub(crate) struct PyConstantsProvider(pub(crate) HostObj);

impl ConstantsProvider for PyConstantsProvider {
    fn get<'a>(&'a self, cx: &CallCx, tenant_id: &str) -> PortFuture<'a, SharedLoopConstants> {
        self.0
            .call_async(cx, &RC_GET, Args::new().pos(s(tenant_id)))
    }
}

pub(crate) const SHAPES: &[Shape] = &[
    SK_LIST,
    SK_LOAD,
    SK_UPSERT,
    SK_CREATE,
    SK_UPDATE,
    SK_DELETE,
    SK_SET_ENABLED,
    SK_LIST_SUBSET,
    SK_LIST_ENABLED_SUBSET,
    SK_LIST_FILES,
    SK_LOAD_FILE,
    BL_PUT,
    BL_PUT_POSITIONAL,
    BL_GET,
    BL_GET_STREAM,
    BL_HEAD,
    BL_EXISTS,
    BL_DELETE,
    BL_LIST_PREFIX,
    RN_CREATE,
    RN_GET,
    RN_UPDATE_STATUS,
    RN_LIST,
    RN_FLUSH_TERMINAL,
    RN_INCREMENT,
    RN_INCREMENT_REFUSED,
    SE_CREATE,
    SE_GET,
    SE_APPEND,
    SE_LIST,
    TD_READ,
    TD_WRITE,
    SI_INDEX,
    SI_SEARCH,
    SI_DELETE,
    ME_WRITE,
    ME_WRITE_PROVENANCE,
    ME_RECALL,
    ME_SEARCH,
    ME_GET,
    ME_DELETE,
    ME_LIST,
    MP_REVIEW,
    MS_SCAN,
    WS_WRITE,
    WS_READ,
    WS_SEARCH,
    WS_LIST,
    WS_DELETE,
    WS_CLEAR,
    AD_LIST,
    AD_GET,
    AD_DISPATCH,
    RC_GET,
];
