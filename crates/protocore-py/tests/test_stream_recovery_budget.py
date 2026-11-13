# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Where the run's recovery budget lives, and what reaching it costs a turn.

A budget nobody handed the engine is the crate's own: the turn draws on it
and settles it without any call into Python, and a read of
``engine.recovery_budget`` turns it into the host's object, carrying what
the turn drew. A budget the host put on the run state is the only copy: the
turn draws on and settles that very object through the drive's own way to
the host (inline calls on the loop's thread), and no runtime worker takes
the GIL for it. The GIL count needs the ``count-gil`` feature; a build
without it skips those tests.
"""
from __future__ import annotations

from typing import Any

import pytest

from protocore._rs import runtime_info
from protocore.contracts.llm import LLMContextWindowExceeded
from protocore.contracts.recovery import RecoveryBudget
from protocore.contracts.types import Message, MessageRole, TextBlock


def _engine(llm: Any = None, **rc: Any) -> Any:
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
            tool_rules_mark_key="k", rc=LoopConstants(recovery_budget_max_attempts=5, **rc),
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


def _counts_gil() -> bool:
    """Whether this build counts the GIL entries made on the runtime's workers
    (feature ``count-gil``); a release wheel does not, and a test of that
    count is skipped there rather than reading zero on both sides."""
    return "py_enter_on_workers" in runtime_info()


needs_gil_count = pytest.mark.skipif(not _counts_gil(), reason="needs the count-gil feature")


async def _turn(engine: Any, outcome: str = "completed") -> dict[str, int]:
    before = runtime_info()
    events = [event async for event in engine.run(_hello())]
    after = runtime_info()
    assert events[-1].payload["outcome"] == outcome
    return {key: after[key] - before[key] for key in after}


def _empty_rounds() -> Any:
    """A provider that answers nothing: every round is an empty one."""
    from protocore.tests_support.adapters import InMemoryLLMProvider

    llm = InMemoryLLMProvider()
    for _ in range(3):
        llm.queue_response(text="")
    return llm


async def test_the_engines_own_budget_carries_what_the_turn_drew() -> None:
    # One empty round is drawn on the budget, the second is past the bound
    # and ends the turn: nothing answered, so nothing settled the draw.
    engine = _engine(_empty_rounds(), max_consecutive_empty_responses=1)
    await _turn(engine, "failed")
    # The first read hands the host the crate's budget, as the turn left it.
    budget = engine.recovery_budget
    assert isinstance(budget, RecoveryBudget)
    assert budget.max_attempts == 5 and budget.attempts == 1
    assert budget.by_kind == {"empty_response": 1}
    assert engine.recovery_budget is budget
    assert engine.run_state.recovery_budget is budget


@needs_gil_count
@pytest.mark.turn_paths("consumer", "runtime")
async def test_the_engines_own_budget_is_drawn_without_a_worker_taking_the_gil() -> None:
    engine = _engine(_empty_rounds(), max_consecutive_empty_responses=1)
    spent = await _turn(engine, "failed")
    assert spent["py_enter_on_workers"] == 0


async def test_a_budget_the_host_gave_is_the_one_the_turn_settles() -> None:
    engine = _engine()
    given = RecoveryBudget(max_attempts=5, attempts=2, by_kind={"redrive": 2}, started_at=1.0)
    engine.run_state.recovery_budget = given
    spent = await _turn(engine)
    own = await _turn(_engine())
    # The answered round settled the host's own object, in place, through
    # the drive's calls to the host.
    assert engine.run_state.recovery_budget is given
    assert engine.recovery_budget is given
    assert given.attempts == 0 and given.by_kind == {} and given.started_at is None
    assert spent["inline_host_calls"] > own["inline_host_calls"]


@needs_gil_count
@pytest.mark.turn_paths("consumer", "runtime")
async def test_a_budget_the_host_gave_is_settled_without_a_worker_taking_the_gil() -> None:
    engine = _engine()
    engine.run_state.recovery_budget = RecoveryBudget(max_attempts=5, attempts=2)
    spent = await _turn(engine)
    assert spent["py_enter_on_workers"] == 0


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


@needs_gil_count
@pytest.mark.turn_paths("consumer", "runtime")
async def test_a_context_overflow_on_the_hosts_budget_takes_no_gil_on_a_worker() -> None:
    engine = _engine(_OverflowOnce())
    engine.run_state.recovery_budget = _Recording(max_attempts=5)
    spent = await _turn(engine)
    assert engine.run_state.recovery_budget.__dict__["drawn"] == ["context_overflow"]
    assert spent["py_enter_on_workers"] == 0


class _SettleRaises(RecoveryBudget):
    def settle(self) -> None:
        raise RuntimeError("settle refused")


class _DrawRaises(RecoveryBudget):
    def draw(self, kind: Any, now: float | None = None) -> bool:
        raise RuntimeError("draw refused")


async def _raised_from_turn(engine: Any) -> tuple[BaseException, list[Any]]:
    events: list[Any] = []
    with pytest.raises(RuntimeError) as raised:
        async for event in engine.run(_hello()):
            events.append(event)
    return raised.value, events


@pytest.mark.parametrize(
    ("budget", "llm", "message"),
    [
        # The answered round settles the budget.
        (_SettleRaises, None, "settle refused"),
        # The empty round draws on it.
        (_DrawRaises, "empty", "draw refused"),
    ],
)
async def test_what_the_hosts_budget_raises_leaves_the_turn(budget: Any, llm: Any, message: str) -> None:
    from protocore.runtime.events.types import EventType
    from protocore.runtime.loop_state import LoopState

    if llm == "empty":
        llm = _empty_rounds()
        llm.queue_response(text="hi there")
    engine = _engine(llm)
    engine.run_state.recovery_budget = budget(max_attempts=5)
    error, events = await _raised_from_turn(engine)
    # As the reference lets the method's exception out of the turn: no
    # terminal stop, no outcome, the run left where the exception found it.
    assert str(error) == message
    assert not any(event.type is EventType.MESSAGE_STOP for event in events)
    assert engine.state is LoopState.RUNNING


async def test_repr_eq_and_reduce_see_the_budget_the_turn_drew_before_any_read() -> None:
    import copy
    import dataclasses

    from protocore.contracts.run_state import RunScopedState

    def with_budget(state: Any, budget: Any) -> RunScopedState:
        # Every other field as the state holds it, read by name; the budget's
        # own field is not read here.
        fields = {f.name: getattr(state, f.name) for f in dataclasses.fields(state) if f.name != "recovery_budget"}
        return RunScopedState(**fields, recovery_budget=budget)

    # Nothing reads the field before repr, == and __reduce__ (copy) do: the
    # budget is still the crate's when each of them runs.
    for read in ("repr", "eq", "reduce"):
        engine = _engine(_empty_rounds(), max_consecutive_empty_responses=1)
        await _turn(engine, "failed")
        state = engine.run_state
        if read == "repr":
            shown = repr(state)
            assert "attempts=1" in shown and "'empty_response': 1" in shown
        elif read == "eq":
            assert state != with_budget(state, None)
        else:
            copied = copy.copy(state)
            assert copied.recovery_budget.attempts == 1
            # The copy holds the field's own object, as a shallow copy of a
            # dataclass does.
            assert copied.recovery_budget is state.recovery_budget
        # After the read: the same values.
        held = state.recovery_budget
        assert held.attempts == 1 and held.by_kind == {"empty_response": 1}
        same = RecoveryBudget(max_attempts=5, attempts=1, by_kind={"empty_response": 1}, started_at=held.started_at)
        assert state == with_budget(state, same)


@pytest.mark.turn_paths("consumer", "runtime")
async def test_a_read_in_the_middle_of_a_turn_loses_no_draw() -> None:
    def engine() -> Any:
        llm = _empty_rounds()
        llm.queue_response(text="")
        return _engine(llm, max_consecutive_empty_responses=3)

    unread = engine()
    await _turn(unread, "failed")
    expected = unread.recovery_budget.by_kind
    assert expected == {"empty_response": 1}

    # The host takes the budget over at every event while the turn keeps
    # drawing on it: each draw is made either before the read (and is in
    # what the read made) or on the host's object.
    for at in range(1, 8):
        read = engine()
        seen = None
        count = 0
        async for _ in read.run(_hello()):
            count += 1
            if count == at:
                seen = read.run_state.recovery_budget
        held = read.run_state.recovery_budget
        assert seen is None or seen is held
        assert held.by_kind == expected
