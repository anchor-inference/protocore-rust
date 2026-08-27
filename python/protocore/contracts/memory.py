# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""IMemory Protocol — native data types, Python Protocol + errors."""
from __future__ import annotations

from collections.abc import Sequence
from datetime import datetime
from enum import StrEnum
from typing import Any, Protocol, runtime_checkable

from protocore._native.contracts.memory import (
    MEMORY_BLOCKED_PLACEHOLDER,
    MEMORY_KINDS,
    MemoryHit,
    MemoryRecord,
    MemoryWriteResult,
    ScopeRef,
    blocked_memory_placeholder,
)


class MemoryScope(StrEnum):
    """The scope a memory record is filed under.

    ``global`` is a Python keyword, so the member is :attr:`global_` with
    value ``"global"``.
    """

    global_ = "global"
    user = "user"
    project = "project"
    session = "session"
    agent = "agent"
    custom = "custom"


class MemoryWriteDecision(StrEnum):
    """Which branch the two-stage idempotent write took."""

    created = "created"
    merged = "merged"
    skipped = "skipped"


DEFAULT_RECALL_SCOPES: tuple[MemoryScope, ...] = (
    MemoryScope.session,
    MemoryScope.project,
    MemoryScope.user,
    MemoryScope.global_,
)


class MemoryError(Exception):
    """Base class for memory-subsystem domain errors."""


class MemoryNotFoundError(MemoryError):
    """Requested memory id is unknown for the given tenant+scope."""


class MemoryStoreUnavailableError(MemoryError):
    """Backing store is temporarily unreachable."""


class MemoryConflictError(MemoryError):
    """Optimistic-concurrency (drift-guard) failure on a write."""


@runtime_checkable
class IMemory(Protocol):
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
    ) -> MemoryWriteResult: ...

    async def recall(
        self,
        tenant_id: str,
        query: str,
        *,
        scopes: Sequence[MemoryScope] | None = None,
        scope_keys: dict[MemoryScope, str] | None = None,
        kinds: Sequence[str] | None = None,
        limit: int = 10,
    ) -> Sequence[MemoryHit]: ...

    async def search(
        self,
        tenant_id: str,
        query: str,
        *,
        scopes: Sequence[MemoryScope] | None = None,
        scope_keys: dict[MemoryScope, str] | None = None,
        kinds: Sequence[str] | None = None,
        limit: int = 20,
    ) -> Sequence[MemoryHit]: ...

    async def get(self, tenant_id: str, memory_id: str) -> MemoryRecord: ...

    async def delete(
        self,
        tenant_id: str,
        memory_id: str,
        *,
        expected_version: int | None = None,
    ) -> bool: ...

    async def list(
        self,
        tenant_id: str,
        *,
        scope: MemoryScope | None = None,
        scope_key: str | None = None,
        kinds: Sequence[str] | None = None,
        limit: int = 100,
        offset: int = 0,
    ) -> Sequence[MemoryRecord]: ...


@runtime_checkable
class IMemoryContentScanner(Protocol):
    def scan(self, text: str) -> str | None: ...


__all__ = [
    "DEFAULT_RECALL_SCOPES",
    "MEMORY_BLOCKED_PLACEHOLDER",
    "MEMORY_KINDS",
    "IMemory",
    "IMemoryContentScanner",
    "MemoryConflictError",
    "MemoryError",
    "MemoryHit",
    "MemoryNotFoundError",
    "MemoryRecord",
    "MemoryScope",
    "MemoryStoreUnavailableError",
    "MemoryWriteDecision",
    "MemoryWriteResult",
    "ScopeRef",
    "blocked_memory_placeholder",
]
