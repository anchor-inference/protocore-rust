# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Tool ABC + native ToolContext."""
from __future__ import annotations

from abc import ABC, abstractmethod
from typing import Any, Final

from protocore._native.contracts.tools import (
    SUBAGENT_DISPATCH_GROUP_METADATA_KEY,
    SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    SUBAGENT_TREE_PERMIT_METADATA_KEY,
    ToolContext,
)
from protocore.contracts.types import ToolDefinition, ToolResult
from protocore.contracts.verification import EvidenceProducerBinding, RunTreeOrigin


class ToolError(Exception):
    """Base class for tool-domain errors."""


class ToolInvocationError(ToolError):
    """Tool raised during invocation; caught by dispatcher."""


class ToolPolicyDenied(ToolError):
    """Tool invocation blocked by safety policy."""


class Tool(ABC):
    """Adapter-bound tool. All default tools live in the host."""

    @property
    def evidence_producer(self) -> EvidenceProducerBinding | None:
        return None

    @property
    @abstractmethod
    def name(self) -> str: ...

    @property
    @abstractmethod
    def definition(self) -> ToolDefinition: ...

    @abstractmethod
    async def invoke(
        self,
        context: ToolContext,
        arguments: dict[str, Any],
    ) -> ToolResult: ...


__all__ = [
    "SUBAGENT_DISPATCH_GROUP_METADATA_KEY",
    "SUBAGENT_DISPATCH_ORDER_METADATA_KEY",
    "SUBAGENT_TREE_PERMIT_METADATA_KEY",
    "Tool",
    "ToolContext",
    "ToolError",
    "ToolInvocationError",
    "ToolPolicyDenied",
]
