# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Where the run's recovery budget lives, and what reaching it costs a turn.

A budget nobody handed the engine is the crate's own: an answered round
settles it without any call into Python. A budget the host put on the run
state is the only copy: the turn settles that very object, through the
drive's own way to the host (inline calls on the loop's thread), and takes
the GIL on a worker no more often than a turn over the crate's budget does.
A read of ``engine.recovery_budget`` turns the crate's budget into that
object, carrying what the turn drew.
"""
from __future__ import annotations

from typing import Any

import pytest

from protocore._rs import runtime_info
from protocore.contracts.llm import LLMContextWindowExceeded
from protocore.contracts.recovery import RecoveryBudget
from protocore.contracts.types import Message, MessageRole, TextBlock


def _engine(llm: Any = None) -> Any:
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

    if llm is None:
        llm = InMemoryLLMProvider()
        llm.queue_response(text="hi there")
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
            tool_rules_mark_key="k", rc=LoopConstants(recovery_budget_max_attempts=5),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _hello() -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])


async def _turn(engine: Any) -> dict[str, int]:
    before = runtime_info()
    events = [event async for event in engine.run(_hello())]
    after = runtime_info()
    assert events[-1].payload["outcome"] == "completed"
    return {
        key: after.get(key, 0) - before.get(key, 0)
        for key in ("py_enter_on_workers", "inline_host_calls")
    }


async def test_the_engines_own_budget_is_settled_without_a_worker_taking_the_gil() -> None:
    engine = _engine()
    await _turn(engine)
    # The first read hands the host the crate's budget, as the turn left it.
    budget = engine.recovery_budget
    assert isinstance(budget, RecoveryBudget)
    assert budget.max_attempts == 5 and budget.attempts == 0
    assert engine.recovery_budget is budget
    assert engine.run_state.recovery_budget is budget


async def test_a_budget_the_host_gave_is_the_one_the_turn_settles() -> None:
    engine = _engine()
    given = RecoveryBudget(max_attempts=5, attempts=2, by_kind={"redrive": 2}, started_at=1.0)
    engine.run_state.recovery_budget = given
    spent = await _turn(engine)
    own = await _turn(_engine())
    # The answered round settled the host's own object, in place.
    assert engine.run_state.recovery_budget is given
    assert engine.recovery_budget is given
    assert given.attempts == 0 and given.by_kind == {} and given.started_at is None
    assert spent["py_enter_on_workers"] == own["py_enter_on_workers"]
    assert spent["inline_host_calls"] > own["inline_host_calls"]


def _counts_gil() -> bool:
    """Whether this build counts the GIL entries made on the runtime's workers
    (feature ``count-gil``); a release wheel does not."""
    return "py_enter_on_workers" in runtime_info()


class _OverflowOnce:
    """A provider that refuses the first request as over the context window,
    then answers as the in-memory provider does."""

    def __new__(cls) -> Any:
        from protocore.tests_support.adapters import InMemoryLLMProvider

        class Provider(InMemoryLLMProvider):
            refused = False

            async def stream_with_tools(self, request: Any) -> Any:
                if not self.refused:
                    self.refused = True
                    raise LLMContextWindowExceeded("too long", context_window=100_000)
                async for event in super().stream_with_tools(request):
                    yield event

        provider = Provider()
        provider.queue_response(text="hi there")
        return provider


class _Recording(RecoveryBudget):
    """The host's budget, recording the kinds it was drawn on."""

    def draw(self, kind: Any, now: float | None = None) -> bool:
        self.__dict__.setdefault("drawn", []).append(str(getattr(kind, "value", kind)))
        return super().draw(kind, now)


@pytest.mark.turn_paths("consumer", "runtime")
async def test_a_context_overflow_draws_on_the_hosts_budget_from_the_loops_thread() -> None:
    engine = _engine(_OverflowOnce())
    given = _Recording(max_attempts=5)
    engine.run_state.recovery_budget = given
    before = runtime_info()
    events = [event async for event in engine.run(_hello())]
    after = runtime_info()
    assert events[-1].payload["outcome"] == "completed"
    # The overflow drew on the host's own object, and the answer settled it.
    assert given.__dict__["drawn"] == ["context_overflow"]
    assert given.attempts == 0
    # Reached through the drive's way to the host, never by a worker
    # entering Python on its own.
    assert after["inline_host_calls"] > before["inline_host_calls"]
    if _counts_gil():
        assert after["py_enter_on_workers"] == before["py_enter_on_workers"]
