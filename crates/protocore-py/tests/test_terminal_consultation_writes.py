# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A consultation the host drives writes into its ``TurnContext`` as it goes.

The pin's policies write ``turn.outcome`` and ``turn.flags`` themselves, so a
consumer of ``policy.apply(turn)`` reads at each event what was written
before it - not only once the generator is spent.
"""
from __future__ import annotations

from collections.abc import AsyncIterator
from typing import Any

import pytest

from protocore.contracts.llm import LLMRequest, LLMStreamEvent
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective, TurnFlags
from protocore.runtime.events import EventType, TurnEvent
from protocore.runtime.forced_terminal import REASON_EXHAUSTED
from protocore.runtime.query import _turn_at
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.turn_policies.terminal_nudge import ForcedTerminalCall, TerminalNudgePolicy
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _LLM:
    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:  # noqa: ARG002
        if False:  # pragma: no cover
            yield

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return 1


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=8_192),
        ),
        llm_provider=_LLM(),  # type: ignore[arg-type]
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _completion(_engine: Any, reason: str) -> AsyncIterator[TurnEvent]:
    for n in range(2):
        yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"n": n, "reason": reason})


def _exhausted_policy() -> TerminalNudgePolicy:
    return TerminalNudgePolicy(
        required=lambda _engine: True,
        append=lambda _engine: None,
        state_change=lambda _engine, _reason: TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={}),
        forced=ForcedTerminalCall(
            answer_delivered=lambda _engine: True,
            tool_registered=lambda _engine: True,
            arm=lambda _engine: True,
            armed=lambda _engine: True,
            release=lambda _engine: None,
            question_pending=lambda _engine: False,
            working_again=lambda _engine: False,
            work_requested=lambda _engine: False,
            write_first_before_sealing=lambda _engine: False,
            slot_taken=lambda _engine: False,
            charge=lambda _engine: 0,
            set_mode=lambda _engine, _mode: None,
            exhausted=lambda _engine: True,
            complete=_completion,
        ),
    )


@pytest.mark.asyncio
async def test_the_outcome_is_the_turns_at_the_first_event() -> None:
    turn = _turn_at(_engine(), TurnFlags(), TurnCoordinate.turn_start, turn_budget=10)
    outcome = turn.outcome
    seen: list[tuple[Any, str]] = []
    async for event in _exhausted_policy().apply(turn):
        seen.append((turn.outcome.directive, turn.outcome.reason))
    assert len(seen) == 2
    # The policy set the directive before the completion's first event.
    assert seen[0] == (TurnDirective.end_turn, REASON_EXHAUSTED)
    assert turn.outcome is outcome


@pytest.mark.asyncio
async def test_a_consumer_that_stops_early_keeps_what_was_written_before() -> None:
    turn = _turn_at(_engine(), TurnFlags(), TurnCoordinate.turn_start, turn_budget=10)
    stream = _exhausted_policy().apply(turn)
    await stream.__anext__()
    await stream.aclose()
    assert (turn.outcome.directive, turn.outcome.reason) == (TurnDirective.end_turn, REASON_EXHAUSTED)
