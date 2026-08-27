# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Pure-core runtime utilities.

Exported so far: token counting, budget derivation, wire-format placeholders,
the chain parser, tool retrieval, the loop state machine, the context bundle
with two-tier compaction, the per-turn streaming envelope, the tool surface —
the catalogue, the permission pipeline, the precondition graph and the
dispatcher — and the per-conversation engine with the records it holds.
"""
from __future__ import annotations

from protocore.runtime.candidate_delivery import CandidateDeliveryGate
from protocore.runtime.context import (
    CompactionAttempt,
    CompactionExhaustedError,
    CompactionState,
    ContextBundle,
    ContextManager,
    Tier1Result,
    Tier2Result,
    TokenBudgets,
    derive_budgets,
)
from protocore.runtime.events import EventType, InMemoryTurnEventBuffer, TurnEvent
from protocore.runtime.loop_state import (
    InvalidStateTransitionError,
    LoopState,
    assert_transition,
    is_terminal,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.tool_dispatch import (
    DispatchErrorKind,
    DispatchOutcome,
    ToolDispatcher,
    consume_sandbox_down_injection_signal,
)
from protocore.runtime.tool_permission import (
    HttpDnsAllowlistPolicy,
    PermissionStage,
    ShellSafetyPolicyAdapter,
    ToolPermissionDecision,
    ToolPermissionGate,
    ToolPermissionOutcome,
    WorkspacePathPolicy,
)
from protocore.runtime.tool_registry import ToolRegistry
from protocore.runtime.usage import TokenUsage

__all__ = [
    "CandidateDeliveryGate",
    "CompactionAttempt",
    "CompactionExhaustedError",
    "CompactionState",
    "ContextBundle",
    "ContextManager",
    "DispatchErrorKind",
    "DispatchOutcome",
    "EventType",
    "HttpDnsAllowlistPolicy",
    "InMemoryTurnEventBuffer",
    "InvalidStateTransitionError",
    "LoopState",
    "PermissionStage",
    "QueryEngine",
    "QueryEngineConfig",
    "ShellSafetyPolicyAdapter",
    "Tier1Result",
    "Tier2Result",
    "TokenBudgets",
    "TokenUsage",
    "ToolDispatcher",
    "ToolPermissionDecision",
    "ToolPermissionGate",
    "ToolPermissionOutcome",
    "ToolRegistry",
    "TurnEvent",
    "WorkspacePathPolicy",
    "assert_transition",
    "consume_sandbox_down_injection_signal",
    "derive_budgets",
    "is_terminal",
]
