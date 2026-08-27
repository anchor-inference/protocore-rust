# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""In-memory adapter implementations of all 12 interfaces.

Each mock implements the same Protocol / ABC the real adapter targets,
keeping tests honest about contract compliance. Per
.

All mocks are deliberately simple — they exist to wire up integration
tests, not benchmark performance. Programmable surfaces (e.g.
``InMemoryLLMProvider.queue_response``) let tests script behavior.
"""
from __future__ import annotations

import asyncio
import hashlib
from collections import defaultdict, deque
from collections.abc import AsyncIterator, Sequence
from datetime import UTC as _UTC
from datetime import datetime
from typing import Any

from protocore.contracts.agent_dispatch import IAgentDispatch, SubagentNotFoundError
from protocore.contracts.blob import BlobNotFoundError, IBlobStore
from protocore.contracts.events import IEventStream
from protocore.contracts.hooks import (
    HookActionKind,
    HookResult,
    HookSpec,
    IHookManager,
)
from protocore.contracts.llm import (
    ILLMProvider,
    LLMRequest,
    LLMResponse,
    LLMResponseUsage,
    LLMStreamEvent,
)
from protocore.contracts.memory import (
    DEFAULT_RECALL_SCOPES,
    IMemory,
    MemoryConflictError,
    MemoryHit,
    MemoryNotFoundError,
    MemoryRecord,
    MemoryScope,
    MemoryWriteDecision,
    MemoryWriteResult,
)
from protocore.contracts.run import IRunStore, RunNotFoundError
from protocore.contracts.search import Hit, IndexDoc, ISearchIndex
from protocore.contracts.session import ISessionStore, SessionNotFoundError
from protocore.contracts.skills import (
    SKILL_ENTRY_MIME_TYPE,
    SKILL_ENTRY_PATH,
    ISkillStore,
    SkillBundle,
    SkillFileRef,
    SkillIndexEntry,
    SkillUpsertInput,
)
from protocore.contracts.todo import ITodoStorage
from protocore.contracts.tool_registry import (
    IToolRegistry,
    ToolVisibilityPolicy,
    policy_admits,
)
from protocore.contracts.tools import Tool
from protocore.contracts.types import (
    BlobMetadata,
    Event,
    HookEvent,
    Message,
    MessageRole,
    Run,
    RunStatus,
    Session,
    SkillManifest,
    StopReason,
    SubagentDef,
    SubagentResult,
    SubagentTask,
    TextBlock,
    Todo,
    ToolDefinition,
)
from protocore.contracts.workspace import (
    DEFAULT_WORKSPACE_LIFECYCLE,
    IWorkspace,
    WorkspaceConflictError,
    WorkspaceHit,
    WorkspaceLifecycle,
    WorkspaceNotFoundError,
    WorkspacePathError,
    WorkspaceQuotaExceededError,
    WorkspaceScope,
    WorkspaceUnit,
    WorkspaceWriteDecision,
    WorkspaceWriteOutcome,
)

# ---------------------------------------------------------------------------
# The stores a wired-up test turn runs through — native
#
# Every one of them stands on the path of a turn: the provider answers the
# summariser on each compaction pass, the blob store takes every shed tool
# result, the event stream takes a snapshot at each tool boundary, and the
# catalogue is consulted before each request. Keeping them in Python would put
# the interpreter back into those loops, so they are the native classes,
# imported here under the names the tests already use.
# ---------------------------------------------------------------------------

from protocore._native.tests_support.adapters import (  # noqa: E402
    InMemoryAgentDispatch,
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemoryRunStore,
    InMemorySearchIndex,
    InMemorySessionStore,
    InMemorySkillStore,
    InMemoryTodoStorage,
    InMemoryToolRegistry,
)

# ``IBlobStore`` is the one contract declared as a plain abstract base rather
# than a protocol, so membership in it is decided by registration and not by
# shape. Everything else here is a runtime-checkable protocol and answers
# ``isinstance`` from the methods the native class already carries.
IBlobStore.register(InMemoryBlobStore)


# ---------------------------------------------------------------------------
# In-memory Memory (IMemory)
# ---------------------------------------------------------------------------


def _normalise_memory_text(text: str) -> str:
    """Lower + collapse whitespace — the canonical form used for the
    idempotency/similarity gate in the fake (and conceptually mirrored by the
    real FTS adapter's ``plainto_tsquery`` normalisation)."""
    return " ".join(text.lower().split())


def _token_jaccard(a: str, b: str) -> float:
    """Cheap lexical similarity in [0, 1] for the fake's CREATE/MERGE/SKIP gate.

    The real adapter uses Postgres ``ts_rank`` / ``pg_trgm``; the fake only
    needs a deterministic, monotone proxy so the contract tests can assert the
    branch decisions without a database.
    """
    ta = set(_normalise_memory_text(a).split())
    tb = set(_normalise_memory_text(b).split())
    if not ta or not tb:
        return 0.0
    return len(ta & tb) / len(ta | tb)


class InMemoryMemory(IMemory):
    """Dict-backed :class:`IMemory` implementing the full behavioural contract.

    Faithful to the spec the docstrings in :mod:`protocore.contracts.memory`
    pin: two-stage idempotent write (lexical similarity gate →
    CREATE/MERGE/SKIP), optimistic drift-guard, scope fan-out recall/search,
    reinforcement signals, tenant isolation. Ranking is a lexical proxy
    (token Jaccard + substring), NOT BM25 — that is the real adapter's job;
    the fake exists so core tests run with no database.
    """

    #: Default dedup threshold the fake applies when the caller passes
    #: ``similarity_threshold=None`` (the real adapter resolves this from
    #: ``RuntimeConstants.memory_write_similarity_threshold``).
    default_similarity_threshold: float = 0.85

    #: Default per-scope soft cap the fake applies when the caller passes
    #: ``max_records_per_scope=None`` (0 = unbounded). Mirrors the real
    #: adapter's ``max_records_per_scope`` dataclass field.
    default_max_records_per_scope: int = 0

    def __init__(self) -> None:
        # keyed by (tenant_id, id)
        self._store: dict[tuple[str, str], MemoryRecord] = {}
        self._counter = 0

    # -- internal helpers ---------------------------------------------------

    def _new_id(self) -> str:
        self._counter += 1
        return f"mem-{self._counter:06d}"

    def _bucket(
        self,
        tenant_id: str,
        scope: MemoryScope,
        scope_key: str,
        kind: str | None,
    ) -> list[MemoryRecord]:
        out: list[MemoryRecord] = []
        for (t, _), rec in self._store.items():
            if t != tenant_id:
                continue
            if rec.scope is not scope or rec.scope_key != scope_key:
                continue
            if kind is not None and rec.kind != kind:
                continue
            out.append(rec)
        return out

    def _trim_bucket(
        self,
        tenant_id: str,
        scope: MemoryScope,
        scope_key: str,
        cap: int,
    ) -> None:
        """Drop least-recently-accessed rows beyond ``cap`` in the bucket.

        Mirrors :meth:`PgMemoryStore._trim_bucket` (LRU by
        ``last_accessed_at`` then ``created_at``). The bucket here is by
        ``(scope, scope_key)`` across all kinds — same as the real adapter.
        """
        rows = [
            rec
            for (t, _), rec in self._store.items()
            if t == tenant_id and rec.scope is scope and rec.scope_key == scope_key
        ]
        if len(rows) <= cap:
            return

        def _recency(rec: MemoryRecord) -> float:
            stamp = rec.last_accessed_at or rec.created_at
            return stamp.timestamp() if stamp else 0.0

        # newest first; everything past the cap is evicted.
        rows.sort(key=lambda r: (_recency(r), r.id), reverse=True)
        for rec in rows[cap:]:
            self._store.pop((tenant_id, rec.id), None)

    # -- write --------------------------------------------------------------

    async def write(
        self,
        tenant_id: str,
        scope: MemoryScope,
        scope_key: str,
        text: str,
        *,
        kind: str = "fact",
        metadata: dict[str, Any] | None = None,
        source_refs: Sequence[str] | None = None,
        salience: float = 0.0,
        similarity_threshold: float | None = None,
        max_records_per_scope: int | None = None,
        expected_version: int | None = None,
    ) -> MemoryWriteResult:
        if not text or not text.strip():
            raise ValueError("memory text must be non-empty")
        if scope is not MemoryScope.global_ and not scope_key:
            raise ValueError(f"scope_key required for scope={scope.value!r}")
        if scope is MemoryScope.global_:
            scope_key = ""

        threshold = (
            similarity_threshold
            if similarity_threshold is not None
            else self.default_similarity_threshold
        )
        cap = (
            max_records_per_scope
            if max_records_per_scope is not None
            else self.default_max_records_per_scope
        )
        new_refs = list(dict.fromkeys(source_refs or []))
        new_meta = dict(metadata or {})

        # Apply the similarity gate over the same (scope, scope_key, kind) bucket.
        best: MemoryRecord | None = None
        best_sim = 0.0
        for rec in self._bucket(tenant_id, scope, scope_key, kind):
            sim = _token_jaccard(rec.text, text)
            if sim > best_sim:
                best_sim, best = sim, rec

        now = datetime.now(_UTC)

        # Resolve the result as CREATE, MERGE, or SKIP.
        if best is None or best_sim < threshold:
            rec = MemoryRecord(
                id=self._new_id(),
                tenant_id=tenant_id,
                scope=scope,
                scope_key=scope_key,
                kind=kind,
                text=text,
                metadata=new_meta,
                source_refs=new_refs,
                salience=salience,
                version=1,
                created_at=now,
                updated_at=now,
            )
            self._store[(tenant_id, rec.id)] = rec
            if cap > 0:
                self._trim_bucket(tenant_id, scope, scope_key, cap)
            return MemoryWriteResult(
                record=rec,
                decision=MemoryWriteDecision.created,
                similarity=best_sim,
            )

        # drift-guard on the MERGE/SKIP target.
        if expected_version is not None and best.version != expected_version:
            raise MemoryConflictError(
                f"memory {best.id} version drift: expected {expected_version}, "
                f"live {best.version}"
            )

        merged_refs = list(dict.fromkeys([*best.source_refs, *new_refs]))
        merged_meta = {**best.metadata, **new_meta}
        normalised_equal = _normalise_memory_text(best.text) == _normalise_memory_text(text)
        adds_information = (
            not normalised_equal
            or merged_refs != best.source_refs
            or merged_meta != best.metadata
            or (salience > best.salience)
        )
        if not adds_information:
            return MemoryWriteResult(
                record=best,
                decision=MemoryWriteDecision.skipped,
                similarity=best_sim,
            )

        merged = best.model_copy(
            update={
                # Prefer the longer/richer text on merge (information-additive).
                "text": text if len(text) > len(best.text) else best.text,
                "metadata": merged_meta,
                "source_refs": merged_refs,
                "salience": max(best.salience, salience),
                "version": best.version + 1,
                "updated_at": now,
            }
        )
        self._store[(tenant_id, merged.id)] = merged
        return MemoryWriteResult(
            record=merged,
            decision=MemoryWriteDecision.merged,
            similarity=best_sim,
        )

    # -- retrieval ----------------------------------------------------------

    def _rank(
        self,
        tenant_id: str,
        query: str,
        scopes: Sequence[MemoryScope] | None,
        scope_keys: dict[MemoryScope, str] | None,
        kinds: Sequence[str] | None,
        limit: int,
    ) -> list[MemoryHit]:
        eff_scopes = tuple(scopes) if scopes else DEFAULT_RECALL_SCOPES
        keys = scope_keys or {}
        kind_set = set(kinds) if kinds else None
        q = _normalise_memory_text(query)

        candidates: list[tuple[float, MemoryRecord]] = []
        for (t, _), rec in self._store.items():
            if t != tenant_id:
                continue
            if rec.scope not in eff_scopes:
                continue
            # resolve the scope key: global is fixed "", others must match the
            # caller-supplied key for that scope.
            if rec.scope is MemoryScope.global_:
                pass
            else:
                want = keys.get(rec.scope)
                if want is None or want != rec.scope_key:
                    continue
            if kind_set is not None and rec.kind not in kind_set:
                continue
            if not q:
                # empty query → recency-ordered (score by updated_at epoch).
                candidates.append((rec.updated_at.timestamp(), rec))
                continue
            sim = _token_jaccard(rec.text, query)
            substring_bonus = 0.5 if q in _normalise_memory_text(rec.text) else 0.0
            score = sim + substring_bonus
            if score <= 0.0:
                continue
            candidates.append((score, rec))

        candidates.sort(key=lambda pair: (pair[0], pair[1].updated_at.timestamp()), reverse=True)
        top = candidates[:limit]

        # reinforcement: bump access_count + last_accessed_at on returned rows.
        now = datetime.now(_UTC)
        hits: list[MemoryHit] = []
        for score, rec in top:
            reinforced = rec.model_copy(
                update={
                    "access_count": rec.access_count + 1,
                    "last_accessed_at": now,
                }
            )
            self._store[(tenant_id, rec.id)] = reinforced
            hits.append(MemoryHit(record=reinforced, score=float(score)))
        return hits

    async def recall(
        self,
        tenant_id: str,
        query: str,
        *,
        scopes: Sequence[MemoryScope] | None = None,
        scope_keys: dict[MemoryScope, str] | None = None,
        kinds: Sequence[str] | None = None,
        limit: int = 10,
    ) -> Sequence[MemoryHit]:
        return self._rank(tenant_id, query, scopes, scope_keys, kinds, limit)

    async def search(
        self,
        tenant_id: str,
        query: str,
        *,
        scopes: Sequence[MemoryScope] | None = None,
        scope_keys: dict[MemoryScope, str] | None = None,
        kinds: Sequence[str] | None = None,
        limit: int = 20,
    ) -> Sequence[MemoryHit]:
        return self._rank(tenant_id, query, scopes, scope_keys, kinds, limit)

    # -- crud ---------------------------------------------------------------

    async def get(self, tenant_id: str, memory_id: str) -> MemoryRecord:
        rec = self._store.get((tenant_id, memory_id))
        if rec is None:
            raise MemoryNotFoundError(f"memory {memory_id} not found")
        return rec

    async def delete(
        self,
        tenant_id: str,
        memory_id: str,
        *,
        expected_version: int | None = None,
    ) -> bool:
        rec = self._store.get((tenant_id, memory_id))
        if rec is None:
            return False
        if expected_version is not None and rec.version != expected_version:
            raise MemoryConflictError(
                f"memory {memory_id} version drift: expected {expected_version}, "
                f"live {rec.version}"
            )
        del self._store[(tenant_id, memory_id)]
        return True

    async def list(
        self,
        tenant_id: str,
        *,
        scope: MemoryScope | None = None,
        scope_key: str | None = None,
        kinds: Sequence[str] | None = None,
        limit: int = 100,
        offset: int = 0,
    ) -> Sequence[MemoryRecord]:
        kind_set = set(kinds) if kinds else None
        rows = [
            rec
            for (t, _), rec in self._store.items()
            if t == tenant_id
            and (scope is None or rec.scope is scope)
            and (scope_key is None or rec.scope_key == scope_key)
            and (kind_set is None or rec.kind in kind_set)
        ]
        rows.sort(key=lambda r: (r.updated_at.timestamp(), r.id), reverse=True)
        return rows[offset : offset + limit]


# ---------------------------------------------------------------------------
# In-memory Workspace
# ---------------------------------------------------------------------------


def _path_safe(path: str) -> str:
    """Validate + canonicalise a workspace-relative path (fake mirror of the
    real adapter's ``_validate_relative_path``)."""
    if not path or not path.strip():
        raise WorkspacePathError("empty path denied")
    if any(0 <= ord(c) < 0x20 for c in path):
        raise WorkspacePathError(f"control character denied: {path!r}")
    if "\\" in path:
        raise WorkspacePathError(f"backslash denied: {path!r}")
    if path.startswith("/"):
        raise WorkspacePathError(f"absolute path denied: {path!r}")
    parts = path.split("/")
    if any(p == ".." for p in parts):
        raise WorkspacePathError(f"parent-traversal denied: {path!r}")
    if any(p == "" for p in parts):
        raise WorkspacePathError(f"empty segment denied: {path!r}")
    return path


class InMemoryWorkspace(IWorkspace):
    """Dict-backed :class:`IWorkspace` implementing the full behavioural contract.

    Faithful to the spec the docstrings in
    :mod:`protocore.contracts.workspace` pin: atomic idempotent write
    (CREATE/REPLACE/UNCHANGED keyed by ``(scope, scope_key, path)``), hard quota
    refusal, scratch soft-cap LRU GC, optimistic drift-guard, scope-fan-out
    lexical search, reinforcement signals, tenant isolation, lifecycle teardown.
    Ranking is a lexical proxy (token Jaccard + substring), NOT BM25 — that is
    the real adapter's job; the fake exists so core tests run with no database.
    """

    #: Defaults applied when the caller passes the corresponding cap as ``None``
    #: (0 = unbounded). The real adapter resolves these from RuntimeConstants.
    default_max_bytes: int = 1_048_576
    default_max_units_per_scope: int = 256
    default_max_scope_bytes: int = 33_554_432
    #: Bounded prefix indexed as searchable_text for a text body.
    searchable_text_max_bytes: int = 65_536

    def __init__(self) -> None:
        # keyed by (tenant_id, scope_value, scope_key, path) → the full unit
        # (with body bytes in ``content``).
        self._store: dict[tuple[str, str, str, str], WorkspaceUnit] = {}
        self._counter = 0

    # -- internal helpers ---------------------------------------------------

    def _new_id(self) -> str:
        self._counter += 1
        return f"ws-{self._counter:06d}"

    def _key(
        self, tenant_id: str, scope: WorkspaceScope, scope_key: str, path: str
    ) -> tuple[str, str, str, str]:
        return (tenant_id, scope.value, scope_key, path)

    def _scope_units(
        self, tenant_id: str, scope: WorkspaceScope, scope_key: str
    ) -> list[WorkspaceUnit]:
        return [
            u
            for (t, sv, sk, _), u in self._store.items()
            if t == tenant_id and sv == scope.value and sk == scope_key
        ]

    def _scope_bytes(
        self, tenant_id: str, scope: WorkspaceScope, scope_key: str
    ) -> int:
        return sum(
            u.size_bytes for u in self._scope_units(tenant_id, scope, scope_key)
        )

    def _gc(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        max_units: int,
        max_scope_bytes: int,
        *,
        protect_id: str | None = None,
        refuse_if_over: bool = True,
    ) -> list[str]:
        """Evict least-recently-accessed SCRATCH units until within both caps.

        Mirrors :meth:`PgWorkspaceStore._gc_scope` exactly: durable units are
        never evicted, the just-written unit (``protect_id``) is never a
        victim, and if the scope is still over cap after exhausting every other
        eligible scratch victim the write is REFUSED with
        :class:`WorkspaceQuotaExceededError` (the caller has already mutated
        ``self._store``, so the caller must roll back) rather than returning a
        unit that GC then evicted. The PRE-write byte reclaim passes
        ``refuse_if_over=False`` (it only opens byte headroom before the new row
        exists; the post-write pass owns refusal).
        """
        evicted: list[str] = []

        def _over() -> bool:
            units = self._scope_units(tenant_id, scope, scope_key)
            if max_units > 0 and len(units) > max_units:
                return True
            if max_scope_bytes > 0:
                total = sum(u.size_bytes for u in units)
                if total > max_scope_bytes:
                    return True
            return False

        while _over():
            scratch = [
                u
                for u in self._scope_units(tenant_id, scope, scope_key)
                if u.lifecycle is WorkspaceLifecycle.scratch
                and u.id != protect_id  # never evict the just-written unit
            ]
            if not scratch:
                break  # only durable / the protected new unit left — give up

            def _recency(u: WorkspaceUnit) -> float:
                stamp = u.last_accessed_at or u.created_at
                return stamp.timestamp() if stamp else 0.0

            # oldest first → evict the least-recently-accessed scratch unit.
            scratch.sort(key=lambda u: (_recency(u), u.id))
            victim = scratch[0]
            self._store.pop(
                self._key(tenant_id, scope, victim.scope_key, victim.path), None
            )
            evicted.append(victim.path)

        if refuse_if_over and _over():
            raise WorkspaceQuotaExceededError(
                f"scope {scope.value}/{scope_key} cannot admit a new unit within "
                f"caps (units<={max_units}, bytes<={max_scope_bytes}) after "
                "evicting all reclaimable scratch units"
            )
        return evicted

    # -- write --------------------------------------------------------------

    async def write(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        path: str,
        content: bytes,
        *,
        lifecycle: WorkspaceLifecycle = DEFAULT_WORKSPACE_LIFECYCLE,
        content_type: str | None = None,
        summary: str | None = None,
        metadata: dict[str, Any] | None = None,
        source_refs: Sequence[str] | None = None,
        max_bytes: int | None = None,
        max_units_per_scope: int | None = None,
        max_scope_bytes: int | None = None,
        searchable_text_max_bytes: int | None = None,
        expected_version: int | None = None,
    ) -> WorkspaceWriteOutcome:
        if not scope_key:
            raise WorkspacePathError(f"scope_key required for scope={scope.value!r}")
        path = _path_safe(path)
        hard_bytes = max_bytes if max_bytes is not None else self.default_max_bytes
        cap_units = (
            max_units_per_scope
            if max_units_per_scope is not None
            else self.default_max_units_per_scope
        )
        cap_scope_bytes = (
            max_scope_bytes
            if max_scope_bytes is not None
            else self.default_max_scope_bytes
        )
        cap_searchable = (
            searchable_text_max_bytes
            if searchable_text_max_bytes is not None
            else self.searchable_text_max_bytes
        )
        size = len(content)
        if hard_bytes > 0 and size > hard_bytes:
            raise WorkspaceQuotaExceededError(
                f"unit {path!r} is {size} bytes > per-unit cap {hard_bytes}"
            )

        sha = hashlib.sha256(content).hexdigest()
        new_meta = dict(metadata or {})
        new_refs = list(dict.fromkeys(source_refs or []))
        # text decode for the searchable index (binary → empty searchable_text).
        # A NUL byte marks the body BINARY (canonical indicator; mirrors the real
        # PgWorkspaceStore where a PG ``text`` column cannot hold a NUL).
        if b"\x00" in content:
            searchable = ""
            ctype = content_type or "application/octet-stream"
        else:
            try:
                decoded = content.decode("utf-8")
                # 0 = index the whole body; >0 = bounded prefix (char proxy for
                # the real adapter's byte cap — the fake exists so core tests run
                # with no DB).
                searchable = decoded if cap_searchable <= 0 else decoded[:cap_searchable]
                ctype = content_type or "text/plain; charset=utf-8"
            except UnicodeDecodeError:
                searchable = ""
                ctype = content_type or "application/octet-stream"

        now = datetime.now(_UTC)
        key = self._key(tenant_id, scope, scope_key, path)
        existing = self._store.get(key)

        if existing is None:
            # hard scope-byte ceiling check on CREATE.
            if cap_scope_bytes > 0:
                projected = (
                    self._scope_bytes(tenant_id, scope, scope_key) + size
                )
                if projected > cap_scope_bytes:
                    # PRE-write byte reclaim: BYTE-only (max_units=0) + non-
                    # refusing — no new-unit row exists to protect yet; the unit
                    # cap + refusal are owned by the POST-write GC below.
                    self._gc(
                        tenant_id, scope, scope_key, 0, cap_scope_bytes - size,
                        protect_id=None, refuse_if_over=False,
                    )
                    projected = (
                        self._scope_bytes(tenant_id, scope, scope_key) + size
                    )
                    if projected > cap_scope_bytes:
                        raise WorkspaceQuotaExceededError(
                            f"scope {scope.value}/{scope_key} would exceed byte "
                            f"budget {cap_scope_bytes} (projected {projected})"
                        )
            unit = WorkspaceUnit(
                id=self._new_id(),
                tenant_id=tenant_id,
                scope=scope,
                scope_key=scope_key,
                path=path,
                lifecycle=lifecycle,
                size_bytes=size,
                sha256=sha,
                content_type=ctype,
                searchable_text=searchable,
                summary=summary,
                metadata=new_meta,
                source_refs=new_refs,
                content=content,
                version=1,
                created_at=now,
                updated_at=now,
            )
            self._store[key] = unit
            try:
                evicted = self._gc(
                    tenant_id, scope, scope_key, cap_units, cap_scope_bytes,
                    protect_id=unit.id,
                )
            except WorkspaceQuotaExceededError:
                # Roll back the just-inserted row (the real adapter's
                # transaction does this automatically) so we never leak a unit
                # that GC could not fit.
                self._store.pop(key, None)
                raise
            return WorkspaceWriteOutcome(
                unit=unit.model_copy(update={"content": None}),
                decision=WorkspaceWriteDecision.created,
                evicted_paths=evicted,
            )

        # exists — drift-guard on REPLACE.
        if expected_version is not None and existing.version != expected_version:
            raise WorkspaceConflictError(
                f"workspace unit {path!r} version drift: expected "
                f"{expected_version}, live {existing.version}"
            )

        unchanged = (
            existing.sha256 == sha
            and existing.lifecycle is lifecycle
            and existing.summary == summary
            and existing.metadata == new_meta
            and list(existing.source_refs) == new_refs
        )
        if unchanged:
            return WorkspaceWriteOutcome(
                unit=existing.model_copy(update={"content": None}),
                decision=WorkspaceWriteDecision.unchanged,
                evicted_paths=[],
            )

        replaced = existing.model_copy(
            update={
                "lifecycle": lifecycle,
                "size_bytes": size,
                "sha256": sha,
                "content_type": ctype,
                "searchable_text": searchable,
                "summary": summary,
                "metadata": new_meta,
                "source_refs": new_refs,
                "content": content,
                "version": existing.version + 1,
                "updated_at": now,
            }
        )
        self._store[key] = replaced
        try:
            evicted = self._gc(
                tenant_id, scope, scope_key, cap_units, cap_scope_bytes,
                protect_id=replaced.id,
            )
        except WorkspaceQuotaExceededError:
            # Restore the prior row (the real adapter's transaction rolls the
            # UPDATE back) so a refused replace leaves the unit untouched.
            self._store[key] = existing
            raise
        return WorkspaceWriteOutcome(
            unit=replaced.model_copy(update={"content": None}),
            decision=WorkspaceWriteDecision.replaced,
            evicted_paths=evicted,
        )

    # -- read ---------------------------------------------------------------

    async def read(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        path: str,
    ) -> WorkspaceUnit:
        path = _path_safe(path)
        key = self._key(tenant_id, scope, scope_key, path)
        unit = self._store.get(key)
        if unit is None:
            raise WorkspaceNotFoundError(
                f"workspace unit {path!r} not found in {scope.value}/{scope_key}"
            )
        reinforced = unit.model_copy(
            update={
                "access_count": unit.access_count + 1,
                "last_accessed_at": datetime.now(_UTC),
            }
        )
        self._store[key] = reinforced
        # read returns the body populated.
        return reinforced

    # -- search -------------------------------------------------------------

    async def search(
        self,
        tenant_id: str,
        query: str,
        *,
        scopes: Sequence[WorkspaceScope] | None = None,
        scope_keys: dict[WorkspaceScope, str] | None = None,
        lifecycles: Sequence[WorkspaceLifecycle] | None = None,
        limit: int = 20,
    ) -> Sequence[WorkspaceHit]:
        eff_scopes = tuple(scopes) if scopes else tuple(WorkspaceScope)
        keys = scope_keys or {}
        life_set = set(lifecycles) if lifecycles else None
        q = _normalise_memory_text(query)

        candidates: list[tuple[float, tuple[str, str, str, str], WorkspaceUnit]] = []
        for k, unit in self._store.items():
            t, _sv, sk, _ = k
            if t != tenant_id:
                continue
            if unit.scope not in eff_scopes:
                continue
            want = keys.get(unit.scope)
            if want is None or want != sk:
                continue
            if life_set is not None and unit.lifecycle not in life_set:
                continue
            haystack = " ".join(
                [unit.path, unit.searchable_text, unit.summary or ""]
            )
            if not q:
                candidates.append((unit.updated_at.timestamp(), k, unit))
                continue
            sim = _token_jaccard(haystack, query)
            substring_bonus = 0.5 if q in _normalise_memory_text(haystack) else 0.0
            score = sim + substring_bonus
            if score <= 0.0:
                continue
            candidates.append((score, k, unit))

        candidates.sort(
            key=lambda c: (c[0], c[2].updated_at.timestamp()), reverse=True
        )
        top = candidates[:limit]

        now = datetime.now(_UTC)
        hits: list[WorkspaceHit] = []
        for score, k, unit in top:
            reinforced = unit.model_copy(
                update={
                    "access_count": unit.access_count + 1,
                    "last_accessed_at": now,
                }
            )
            self._store[k] = reinforced
            # search returns manifest-only (no body).
            hits.append(
                WorkspaceHit(
                    unit=reinforced.model_copy(update={"content": None}),
                    score=float(score),
                )
            )
        return hits

    # -- list ---------------------------------------------------------------

    async def list(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        *,
        lifecycles: Sequence[WorkspaceLifecycle] | None = None,
        limit: int = 100,
        offset: int = 0,
    ) -> Sequence[WorkspaceUnit]:
        if not scope_key:
            raise WorkspacePathError(f"scope_key required for scope={scope.value!r}")
        life_set = set(lifecycles) if lifecycles else None
        rows = [
            u
            for u in self._scope_units(tenant_id, scope, scope_key)
            if life_set is None or u.lifecycle in life_set
        ]
        rows.sort(key=lambda u: (u.updated_at.timestamp(), u.id), reverse=True)
        return [
            u.model_copy(update={"content": None})
            for u in rows[offset : offset + limit]
        ]

    # -- delete / clear -----------------------------------------------------

    async def delete(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        path: str,
        *,
        expected_version: int | None = None,
    ) -> bool:
        path = _path_safe(path)
        key = self._key(tenant_id, scope, scope_key, path)
        unit = self._store.get(key)
        if unit is None:
            return False
        if expected_version is not None and unit.version != expected_version:
            raise WorkspaceConflictError(
                f"workspace unit {path!r} version drift: expected "
                f"{expected_version}, live {unit.version}"
            )
        del self._store[key]
        return True

    async def clear_scope(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        *,
        lifecycles: Sequence[WorkspaceLifecycle] | None = None,
    ) -> int:
        if not scope_key:
            raise WorkspacePathError(f"scope_key required for scope={scope.value!r}")
        life_set = set(lifecycles) if lifecycles else None
        victims = [
            self._key(tenant_id, scope, scope_key, u.path)
            for u in self._scope_units(tenant_id, scope, scope_key)
            if life_set is None or u.lifecycle in life_set
        ]
        for k in victims:
            self._store.pop(k, None)
        return len(victims)



__all__ = [
    "InMemoryAgentDispatch",
    "InMemoryBlobStore",
    "InMemoryEventStream",
    "InMemoryHookManager",
    "InMemoryLLMProvider",
    "InMemoryMemory",
    "InMemoryRunStore",
    "InMemorySearchIndex",
    "InMemorySessionStore",
    "InMemorySkillStore",
    "InMemoryTodoStorage",
    "InMemoryToolRegistry",
    "InMemoryWorkspace",
    "_normalise_memory_text",
    "_path_safe",
    "_token_jaccard",
]
