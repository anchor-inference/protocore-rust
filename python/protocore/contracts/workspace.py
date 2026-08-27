# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""IWorkspace Protocol — native data types, Python Protocol + errors."""
from __future__ import annotations

from collections.abc import Sequence
from datetime import datetime
from enum import StrEnum
from typing import Any, Protocol, runtime_checkable

from protocore._native.contracts.workspace import (
    _WORKSPACE_CONTENT_B64_PREFIX,
    WorkspaceHit,
    WorkspaceScopeRef,
    WorkspaceUnit,
    WorkspaceWriteOutcome,
)


class WorkspaceScope(StrEnum):
    """The scope a workspace unit is filed under."""

    session = "session"
    task = "task"
    project = "project"
    knowledge_base = "knowledge_base"


class WorkspaceLifecycle(StrEnum):
    """How long a workspace unit lives."""

    scratch = "scratch"
    durable = "durable"


class WorkspaceWriteDecision(StrEnum):
    """Which branch an idempotent write took."""

    created = "created"
    replaced = "replaced"
    unchanged = "unchanged"


DEFAULT_WORKSPACE_LIFECYCLE: WorkspaceLifecycle = WorkspaceLifecycle.scratch


class WorkspaceError(Exception):
    """Base class for workspace-subsystem domain errors."""


class WorkspaceNotFoundError(WorkspaceError):
    """Requested workspace unit (path) is unknown for the given tenant+scope."""


class WorkspacePathError(WorkspaceError):
    """The supplied path is unsafe / malformed."""


class WorkspaceQuotaExceededError(WorkspaceError):
    """A write would exceed a hard per-tenant/per-scope limit."""


class WorkspaceStoreUnavailableError(WorkspaceError):
    """Backing store is temporarily unreachable."""


class WorkspaceConflictError(WorkspaceError):
    """Optimistic-concurrency (drift-guard) failure on a write/delete."""


@runtime_checkable
class IWorkspace(Protocol):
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
    ) -> WorkspaceWriteOutcome: ...

    async def read(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        path: str,
    ) -> WorkspaceUnit: ...

    async def search(
        self,
        tenant_id: str,
        query: str,
        *,
        scopes: Sequence[WorkspaceScope] | None = None,
        scope_keys: dict[WorkspaceScope, str] | None = None,
        lifecycles: Sequence[WorkspaceLifecycle] | None = None,
        limit: int = 20,
    ) -> Sequence[WorkspaceHit]: ...

    async def list(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        *,
        lifecycles: Sequence[WorkspaceLifecycle] | None = None,
        limit: int = 100,
        offset: int = 0,
    ) -> Sequence[WorkspaceUnit]: ...

    async def delete(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        path: str,
        *,
        expected_version: int | None = None,
    ) -> bool: ...

    async def clear_scope(
        self,
        tenant_id: str,
        scope: WorkspaceScope,
        scope_key: str,
        *,
        lifecycles: Sequence[WorkspaceLifecycle] | None = None,
    ) -> int: ...


__all__ = [
    "DEFAULT_WORKSPACE_LIFECYCLE",
    "_WORKSPACE_CONTENT_B64_PREFIX",
    "IWorkspace",
    "WorkspaceConflictError",
    "WorkspaceError",
    "WorkspaceHit",
    "WorkspaceLifecycle",
    "WorkspaceNotFoundError",
    "WorkspacePathError",
    "WorkspaceQuotaExceededError",
    "WorkspaceScope",
    "WorkspaceScopeRef",
    "WorkspaceStoreUnavailableError",
    "WorkspaceUnit",
    "WorkspaceWriteDecision",
    "WorkspaceWriteOutcome",
]
