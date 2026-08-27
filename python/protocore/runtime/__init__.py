# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Pure-core runtime utilities.

Exported so far: token counting, budget derivation, wire-format placeholders,
the chain parser, tool retrieval, the loop state machine, the context bundle
with two-tier compaction, and the per-turn streaming envelope.
"""
from __future__ import annotations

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

__all__ = [
    "CompactionAttempt",
    "CompactionExhaustedError",
    "CompactionState",
    "ContextBundle",
    "ContextManager",
    "EventType",
    "InMemoryTurnEventBuffer",
    "InvalidStateTransitionError",
    "LoopState",
    "Tier1Result",
    "Tier2Result",
    "TokenBudgets",
    "TurnEvent",
    "assert_transition",
    "derive_budgets",
    "is_terminal",
]
