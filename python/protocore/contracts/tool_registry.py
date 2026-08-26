# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Tool registry contracts — native policy model, Python Protocol."""
from __future__ import annotations

from collections.abc import Sequence
from typing import Protocol, runtime_checkable

from protocore._native.contracts.tool_registry import (
    TOOL_VISIBILITY_POLICY_METADATA_KEY,
    ToolVisibilityPolicy,
    policy_admits,
)
from protocore.contracts.tools import Tool
from protocore.contracts.types import ToolDefinition


@runtime_checkable
class IToolRegistry(Protocol):
    def register(self, tool: Tool) -> None: ...

    def unregister(self, name: str) -> None: ...

    def get(self, name: str) -> Tool | None: ...

    def list_all(self) -> Sequence[Tool]: ...

    def list_for_tenant(
        self,
        tenant_id: str,
        policy: ToolVisibilityPolicy,
    ) -> Sequence[Tool]: ...

    def filter_by_whitelist(self, names: Sequence[str]) -> Sequence[Tool]: ...

    def search(
        self,
        query: str,
        *,
        top_k: int,
        tenant_id: str = "",
        whitelist: Sequence[str] | None = None,
        policy: ToolVisibilityPolicy | None = None,
    ) -> Sequence[Tool]: ...

    def compute_effective_surface(
        self,
        tenant_id: str,
        policy: ToolVisibilityPolicy,
        *,
        query: str = "",
        top_k: int | None = None,
    ) -> Sequence[ToolDefinition]: ...


__all__ = [
    "TOOL_VISIBILITY_POLICY_METADATA_KEY",
    "IToolRegistry",
    "ToolVisibilityPolicy",
    "policy_admits",
]
