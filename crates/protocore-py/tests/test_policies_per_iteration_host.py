# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""PerIterationCompactionPolicy applied by a host to its own engine object.

The crate's policy reads the host's engine (rc, the gates, the backoff),
drives the host's ``compact`` with the reference's keywords and yields its
events; an empty pass backs the gate off.
"""
from __future__ import annotations

import asyncio
import contextvars
import inspect
import threading
from typing import Any

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.turn_policy import TurnCoordinate
from protocore.runtime.events import EventType, TurnEvent
from protocore.runtime.turn_policies.compaction import PerIterationCompactionPolicy


class _Engine:
    def __init__(self) -> None:
        self.rc = LoopConstants(compaction_no_gain_backoff_iterations=2, compaction_min_gain_ratio=0.03)
        self.history: list[Any] = []
        self.compaction_backoff_left = 0
        self.compaction_backoff_prompt_tokens = 0

    def needs_emergency_compaction(self) -> bool:
        return False

    def needs_compaction(self) -> bool:
        return True


@pytest.mark.asyncio
async def test_an_empty_pass_backs_off_and_the_keywords_are_the_pins() -> None:
    engine = _Engine()
    calls: list[dict[str, Any]] = []

    async def compact(eng: Any, **kwargs: Any):  # type: ignore[no-untyped-def]
        assert eng is engine
        calls.append(kwargs)
        yield TurnEvent(
            type=EventType.COMPACTION_COMPLETED,
            run_id="r",
            payload={"tokens_before": 60_000, "tokens_after": 59_900},
        )

    policy = PerIterationCompactionPolicy(
        compact=compact, protect_index=lambda h: 3, prompt_tokens=lambda e: 59_900
    )
    assert policy.name == "per_iteration_compaction"
    assert policy.coordinates == frozenset({TurnCoordinate.iteration_end})
    turn = type("Turn", (), {"engine": engine})()
    steps = policy.apply(turn)
    assert inspect.isasyncgen(steps)
    events = [e async for e in steps]
    assert [e.type for e in events] == [EventType.COMPACTION_COMPLETED]
    assert calls == [{"force": False, "reason": "proactive_per_iteration", "protect_tail_from_index": 3}]
    assert engine.compaction_backoff_left == 2
    assert engine.compaction_backoff_prompt_tokens == 59_900
    assert [e async for e in policy.apply(turn)] == []
    assert engine.compaction_backoff_left == 1


@pytest.mark.asyncio
async def test_a_protect_index_that_raises_is_the_policys_error() -> None:
    engine = _Engine()

    async def compact(eng: Any, **kwargs: Any):  # type: ignore[no-untyped-def]
        if False:
            yield None

    def boom(_history: Any) -> int:
        raise LookupError("no batch")

    policy = PerIterationCompactionPolicy(compact=compact, protect_index=boom, prompt_tokens=lambda e: 0)
    turn = type("Turn", (), {"engine": engine})()
    with pytest.raises(LookupError):
        [e async for e in policy.apply(turn)]


_CV: contextvars.ContextVar[str] = contextvars.ContextVar("per_iteration_protect", default="unset")


@pytest.mark.turn_paths("consumer", "runtime")
@pytest.mark.asyncio
async def test_protect_index_runs_in_the_applying_task_on_the_engines_own_history(turn_path: Any) -> None:
    # The reference evaluates `protect_index(engine.history)` as an argument
    # of its `_compact` call: in the task that applies the policy, on the
    # engine's own list, whatever the list holds.
    engine = _Engine()
    engine.history = [object()]
    main = threading.current_thread()
    applying = asyncio.current_task()
    seen: dict[str, Any] = {}
    _CV.set("set by the applying task")

    def protect(history: Any) -> int:
        seen["history_is_the_engines"] = history is engine.history
        seen["thread_is_the_loops"] = threading.current_thread() is main
        seen["task"] = asyncio.current_task() is applying
        seen["context"] = _CV.get()
        return 0

    async def compact(eng: Any, **kwargs: Any):  # type: ignore[no-untyped-def]
        seen["protect_tail_from_index"] = kwargs["protect_tail_from_index"]
        yield TurnEvent(
            type=EventType.COMPACTION_COMPLETED,
            run_id="r",
            payload={"tokens_before": 10, "tokens_after": 5},
        )

    policy = PerIterationCompactionPolicy(compact=compact, protect_index=protect, prompt_tokens=lambda e: 0)
    turn = type("Turn", (), {"engine": engine})()
    events = [e async for e in policy.apply(turn)]
    assert [e.type for e in events] == [EventType.COMPACTION_COMPLETED]
    assert seen == {
        "history_is_the_engines": True,
        "thread_is_the_loops": True,
        "task": True,
        "context": "set by the applying task",
        "protect_tail_from_index": 0,
    }
