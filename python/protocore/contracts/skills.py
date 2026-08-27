# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""ISkillStore Protocol — native data types, Python Protocol + errors."""
from __future__ import annotations

from collections.abc import Sequence
from typing import Protocol, runtime_checkable

from protocore._native.contracts.skills import (
    SKILL_ENTRY_MIME_TYPE,
    SKILL_ENTRY_PATH,
    SkillBundle,
    SkillFileRef,
    SkillIndexEntry,
    SkillUpsertInput,
)
from protocore.contracts.types import SkillManifest


class SkillStoreError(Exception):
    """Base for skill-store domain errors."""


class SkillNotFoundError(SkillStoreError):
    """Raised when a skill cannot be resolved by id/name."""


class SkillConflictError(SkillStoreError):
    """Raised when a skill name collides with an existing account skill."""


@runtime_checkable
class ISkillStore(Protocol):
    async def list(self, tenant_id: str) -> Sequence[SkillIndexEntry]: ...

    async def load(self, tenant_id: str, skill_id: str) -> SkillBundle: ...

    async def upsert(self, tenant_id: str, manifest: SkillManifest, body: str) -> None: ...

    async def create(self, tenant_id: str, payload: SkillUpsertInput) -> SkillIndexEntry: ...

    async def update(
        self, tenant_id: str, skill_id: str, payload: SkillUpsertInput
    ) -> SkillIndexEntry: ...

    async def delete(self, tenant_id: str, skill_id: str) -> None: ...

    async def set_enabled(self, tenant_id: str, skill_id: str, *, enabled: bool) -> None: ...

    async def list_subset(
        self, tenant_id: str, names: Sequence[str]
    ) -> Sequence[SkillIndexEntry]: ...

    async def list_enabled_subset(
        self, tenant_id: str, names: Sequence[str]
    ) -> Sequence[SkillIndexEntry]: ...

    async def list_files(self, tenant_id: str, skill_id: str) -> Sequence[SkillFileRef]: ...

    async def load_file(self, tenant_id: str, skill_id: str, path: str) -> bytes | None: ...


__all__ = [
    "SKILL_ENTRY_MIME_TYPE",
    "SKILL_ENTRY_PATH",
    "ISkillStore",
    "SkillBundle",
    "SkillConflictError",
    "SkillFileRef",
    "SkillIndexEntry",
    "SkillNotFoundError",
    "SkillStoreError",
    "SkillUpsertInput",
]
