# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""In-flight query-engine phase and its transition table — native."""
from __future__ import annotations

from enum import StrEnum
from typing import Final

from protocore._native.runtime.loop_state import (
    assert_transition,
    is_terminal,
)
from protocore._native.runtime.loop_state import (
    terminal_state_values as _terminal_state_values,
)


class InvalidStateTransitionError(ValueError):
    """Raised when a transition not in the legal table is attempted.

    Carries the offending ``(from_state, to_state)`` pair for telemetry.

    Stated here rather than natively because of what the constructor is: it
    takes the two phases, builds the message from them and keeps both on the
    instance. A caller raises this itself with the pair it was refused over,
    and reads the pair back off one it caught — an extension type built from
    a message alone would answer the second and not the first.
    """

    def __init__(self, from_state: "LoopState", to_state: "LoopState") -> None:
        super().__init__(
            f"invalid LoopState transition: {from_state.value} \u2192 {to_state.value}"
        )
        self.from_state = from_state
        self.to_state = to_state


class LoopState(StrEnum):
    """In-flight :class:`QueryEngine` phase."""

    PENDING = "pending"
    RUNNING = "running"
    AWAITING = "awaiting"
    COMPACTING = "compacting"
    COMPLETED = "completed"
    FAILED = "failed"
    CANCELLED = "cancelled"


# Terminal states — no further transitions allowed. The native transition
# table decides which they are.
TERMINAL_STATES: Final[frozenset[LoopState]] = frozenset(
    LoopState(value) for value in _terminal_state_values()
)

# The transitions each phase permits. The engine asserts them natively; this
# states the same table as a value, for a caller that reads it to decide
# whether a move is possible before making it.
_VALID_TRANSITIONS: Final[dict[LoopState, frozenset[LoopState]]] = {
    LoopState.PENDING: frozenset(
        {
            LoopState.RUNNING,
            LoopState.CANCELLED,
            LoopState.FAILED,
        }
    ),
    LoopState.RUNNING: frozenset(
        {
            LoopState.AWAITING,
            LoopState.COMPACTING,
            LoopState.COMPLETED,
            LoopState.FAILED,
            LoopState.CANCELLED,
        }
    ),
    LoopState.AWAITING: frozenset(
        {
            LoopState.RUNNING,
            LoopState.CANCELLED,
            LoopState.FAILED,
        }
    ),
    LoopState.COMPACTING: frozenset(
        {
            LoopState.RUNNING,
            LoopState.FAILED,
            LoopState.CANCELLED,
        }
    ),
    LoopState.COMPLETED: frozenset(),
    LoopState.FAILED: frozenset(),
    LoopState.CANCELLED: frozenset(),
}

__all__ = [
    "TERMINAL_STATES",
    "_VALID_TRANSITIONS",
    "InvalidStateTransitionError",
    "LoopState",
    "assert_transition",
    "is_terminal",
]
