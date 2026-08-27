# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Hook contracts — native models, Python Protocol."""
from __future__ import annotations

from collections.abc import Sequence
from typing import Any, Final, Literal, Protocol, runtime_checkable

from protocore._native.contracts.hooks import HookInvocation, HookResult, HookSpec
from protocore.contracts.types import HookEvent

HookActionLiteral = Literal["allow", "deny", "modify"]
HookExecutorKind = Literal["http", "prompt", "judge"]
HookFailureMode = Literal["continue", "fail_run"]


class HookActionKind:
    ALLOW: Final[HookActionLiteral] = "allow"
    DENY: Final[HookActionLiteral] = "deny"
    MODIFY: Final[HookActionLiteral] = "modify"


@runtime_checkable
class IHookManager(Protocol):
    async def invoke(
        self,
        event: HookEvent,
        payload: dict[str, Any],
        tenant_id: str,
    ) -> HookResult: ...

    async def register(self, spec: HookSpec) -> None: ...

    async def unregister(self, hook_id: str, tenant_id: str) -> None: ...

    async def list(
        self, tenant_id: str, *, event: HookEvent | None = None
    ) -> Sequence[HookSpec]: ...


__all__ = [
    "HookActionKind",
    "HookActionLiteral",
    "HookExecutorKind",
    "HookFailureMode",
    "HookInvocation",
    "HookResult",
    "HookSpec",
    "IHookManager",
]
