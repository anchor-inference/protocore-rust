# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Loop strategies — direct, and the deep mode's planning step — native."""
from __future__ import annotations

from collections.abc import AsyncIterator
from typing import TYPE_CHECKING, Protocol, runtime_checkable

from protocore._native.runtime.loop_strategies import (
    PLAN_SUMMARY_MAX_LENGTH,
    PLAN_TOOL_NAME,
    DeepStrategy,
    DirectStrategy,
    _DEEP_PLAN_REASONING_ATTR,
    _is_fallback_worthy,
    _logger,
    _normalised_deltas,
    _parse_plan_text,
    _PLAN_FALLBACK_RESPONSE_FORMATS,
    _plan_fallback_instruction,
    _plan_max_tokens,
    _plan_tool_definition,
    _PLAN_RECORDED_RESULT,
    plan_tool_schema,
    select_strategy,
)

if TYPE_CHECKING:
    from protocore.runtime.context.manager import ContextBundle
    from protocore.runtime.events import TurnEvent
    from protocore.runtime.query_engine import QueryEngine


@runtime_checkable
class AgentLoop(Protocol):
    """The per-turn strategy seam.

    ``prepare_turn`` runs once per turn, before the shared assistant-message
    loop. It is an async iterator that may yield envelopes of its own — the
    deep mode's planning step emits one — and leaves the payload the shared
    loop should drive with in the run's own state: unchanged for direct,
    rebuilt to include the planning turn for deep.
    """

    def prepare_turn(
        self,
        engine: QueryEngine,
        context: ContextBundle,
    ) -> AsyncIterator[TurnEvent]:
        """Yield any events produced before the action.

        Declared without ``async def`` per the async-iterator protocol
        convention.
        """
        ...


__all__ = [
    "PLAN_SUMMARY_MAX_LENGTH",
    "PLAN_TOOL_NAME",
    "_DEEP_PLAN_REASONING_ATTR",
    "_PLAN_FALLBACK_RESPONSE_FORMATS",
    "AgentLoop",
    "DeepStrategy",
    "DirectStrategy",
    "_is_fallback_worthy",
    "_logger",
    "_normalised_deltas",
    "_parse_plan_text",
    "_plan_fallback_instruction",
    "_plan_max_tokens",
    "_plan_tool_definition",
    "plan_tool_schema",
    "select_strategy",
]
