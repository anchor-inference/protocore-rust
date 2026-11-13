# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The host's adaptive safety band on the native turn.

The band is whatever the host wired onto ``run_state.adaptive_safety_band``;
the turn asks it for ``current()`` once per request, on the drive's own way
to the host, and takes that many tokens off the request's output budget.
"""
from __future__ import annotations

from typing import Any

import pytest

from protocore._rs import runtime_info
from protocore.contracts.types import Message, MessageRole, TextBlock

#: The default window (49 152) times the output ratio (0.25).
CAP = 12_288


class _Band:
    def __init__(self, value: Any) -> None:
        self.value = value
        self.asked = 0

    def current(self) -> Any:
        self.asked += 1
        if isinstance(self.value, BaseException):
            raise self.value
        return self.value


def _engine(**rc: Any) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
            tool_rules_mark_key="k", rc=LoopConstants(**rc),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _max_tokens(engine: Any, outcome: str = "completed") -> int:
    hello = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])
    events = [event async for event in engine.run(hello)]
    assert events[-1].payload["outcome"] == outcome
    (request,) = engine.llm.calls
    return request.max_tokens


@pytest.mark.parametrize(
    ("value", "expected"),
    [(500, CAP - 500), (0, CAP), (-42, CAP), (10**30, 1), ("700", CAP - 700), (RuntimeError("oh no"), CAP)],
)
async def test_the_band_comes_off_the_requests_output_budget(value: Any, expected: int) -> None:
    engine = _engine()
    band = _Band(value)
    engine.run_state.adaptive_safety_band = band
    assert await _max_tokens(engine) == expected
    assert band.asked == 1


async def test_with_the_kill_switch_off_the_band_is_not_asked() -> None:
    engine = _engine(adaptive_safety_band_enabled=False)
    band = _Band(500)
    engine.run_state.adaptive_safety_band = band
    assert await _max_tokens(engine) == CAP
    assert band.asked == 0


async def test_the_deadline_turn_reclaims_the_band_up_to_the_reserve() -> None:
    engine = _engine(
        terminal_synthesis_output_reserve_tokens=12_000,
        agent_max_seconds=10.0,
        agent_deadline_finalize_slack_seconds=10.0,
    )
    engine.run_state.adaptive_safety_band = _Band(5_000)
    # The run reached its deadline at once, so it winds down after the answer.
    assert await _max_tokens(engine, "wound_down") == 12_000


@pytest.mark.skipif("py_enter_on_workers" not in runtime_info(), reason="needs the count-gil feature")
@pytest.mark.turn_paths("consumer", "runtime")
async def test_the_band_is_asked_without_a_worker_taking_the_gil() -> None:
    engine = _engine()
    band = _Band(500)
    engine.run_state.adaptive_safety_band = band
    before = runtime_info()
    assert await _max_tokens(engine) == CAP - 500
    assert runtime_info()["py_enter_on_workers"] == before["py_enter_on_workers"]
