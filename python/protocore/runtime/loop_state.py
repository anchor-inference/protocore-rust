# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""In-flight query-engine phase and its transition table — native."""
from __future__ import annotations

from enum import StrEnum
from typing import Final

from protocore._native.runtime.loop_state import (
    InvalidStateTransitionError,
    assert_transition,
    is_terminal,
)
from protocore._native.runtime.loop_state import (
    terminal_state_values as _terminal_state_values,
)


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

__all__ = [
    "TERMINAL_STATES",
    "InvalidStateTransitionError",
    "LoopState",
    "assert_transition",
    "is_terminal",
]
