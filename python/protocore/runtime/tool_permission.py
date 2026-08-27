# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``ToolPermissionGate`` — the permission decision pipeline, native.

The stages run in order: the tenant tool whitelist (or a narrower subagent
scope), the per-side-effect-class safety policy, a rate limit core leaves as a
seam for the host, and the ``PreToolUse`` hook, which fires last and may allow,
deny, require approval or rewrite the arguments.

Core ships the default safety policies; a host stacks its own on top with
:meth:`ToolPermissionGate.register_policy`, which keeps this API fixed.
"""
from __future__ import annotations

import logging
from enum import StrEnum
from typing import Any, Final, Protocol, runtime_checkable

from protocore._native.runtime.tool_permission import (
    _DEFAULT_SIDE_EFFECT_MAP as _DEFAULT_SIDE_EFFECT_PAIRS,
    _HELPERS_METADATA_KEY,
    _SHELL_COMMAND_ARG_ALIASES,
    _WORKSPACE_PATH_ARG_ALIASES,
    _session_grant_covers,
    SIDE_EFFECT_HTTP,
    SIDE_EFFECT_SANDBOX,
    SIDE_EFFECT_STATE_ONLY,
    SIDE_EFFECT_WORKSPACE,
    HttpDnsAllowlistPolicy,
    ShellSafetyPolicyAdapter,
    ToolPermissionDecision,
    ToolPermissionGate,
    WorkspacePathPolicy,
)
from protocore.contracts.tools import Tool, ToolContext
from protocore.safety.shell import DefaultShellSafetyPolicy

# Which side effect each tool the runtime ships has, read from the same table
# the gate classifies with.
_DEFAULT_SIDE_EFFECT_MAP: Final[dict[str, str]] = dict(_DEFAULT_SIDE_EFFECT_PAIRS)

_logger = logging.getLogger(__name__)


class ToolPermissionOutcome(StrEnum):
    """Permission gate decision outcome."""

    allow = "allow"
    deny = "deny"
    require_approval = "require_approval"


class PermissionStage(StrEnum):
    """Stage at which a decision was reached (for telemetry)."""

    whitelist = "whitelist"
    safety_policy = "safety_policy"
    rate_limit = "rate_limit"
    hook = "hook"
    default = "default"


@runtime_checkable
class IToolSafetyPolicy(Protocol):
    """Per-side-effect-class safety policy Protocol.

    An implementation checks tool arguments against per-class rules — denied
    paths for workspace tools, deny patterns for sandbox tools, a host
    allowlist for HTTP tools. Stateless: configuration is bound at
    construction.
    """

    def applies_to(self, side_effect_class: str) -> bool:
        """Return ``True`` if this policy handles ``side_effect_class``."""
        ...

    def evaluate(
        self,
        tool: Tool,
        arguments: dict[str, Any],
        ctx: ToolContext,
    ) -> ToolPermissionDecision:
        """Evaluate the call; return :class:`ToolPermissionDecision`."""
        ...


__all__ = [
    "SIDE_EFFECT_HTTP",
    "SIDE_EFFECT_SANDBOX",
    "SIDE_EFFECT_STATE_ONLY",
    "SIDE_EFFECT_WORKSPACE",
    "_DEFAULT_SIDE_EFFECT_MAP",
    "_HELPERS_METADATA_KEY",
    "_SHELL_COMMAND_ARG_ALIASES",
    "_WORKSPACE_PATH_ARG_ALIASES",
    "HttpDnsAllowlistPolicy",
    "IToolSafetyPolicy",
    "PermissionStage",
    "ShellSafetyPolicyAdapter",
    "ToolPermissionDecision",
    "ToolPermissionGate",
    "ToolPermissionOutcome",
    "WorkspacePathPolicy",
    "_logger",
    "_session_grant_covers",
]
