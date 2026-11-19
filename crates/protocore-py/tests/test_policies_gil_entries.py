# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The turn-policy glue takes the GIL only where it does not hold it already.

A worker of the runtime never takes the GIL: a policy the host built from its
own callables, applied on the runtime's path, reads what its callables made on
the loop's thread (counted by a build with the GIL counter, feature
``count-gil``). And a call from Python, which holds the GIL, does not enter the
interpreter again for a default argument.
"""
from __future__ import annotations

import asyncio
from types import SimpleNamespace

import pytest

from conftest import _native
from protocore import _rs

pytestmark = pytest.mark.skipif(
    "py_enter_on_workers" not in _rs.runtime_info() or getattr(_native, "_inline_max_history", None) is None,
    reason="needs the count-gil and rt-testing features",
)


def _event(kind: str, **payload):
    from protocore.runtime.events import EventType, TurnEvent

    return TurnEvent(type=EventType(kind), run_id="r", payload=payload)


class Engine:
    """The host's own engine a policy's ``turn.engine`` is."""

    def __init__(self) -> None:
        from protocore.contracts.runtime_constants import LoopConstants

        self.config = SimpleNamespace(run_id="r", tenant_id="t", session_id="s", rc=LoopConstants())
        self.history: list = []
        self.persisted = 0

    async def persist_snapshot(self) -> None:
        self.persisted += 1


def _on_the_runtime(make):
    """Run ``make()`` with every drive polled by the runtime's workers; the
    entries into the interpreter the workers made meanwhile."""
    force = _native._inline_max_history
    force(0)
    try:
        before = _rs.runtime_info()["py_enter_on_workers"]
        out = asyncio.run(make())
        return out, _rs.runtime_info()["py_enter_on_workers"] - before
    finally:
        force(None)


def test_a_host_long_file_drive_applied_on_the_runtime_takes_no_gil_on_a_worker() -> None:
    from protocore.contracts.turn_policy import TurnContext, TurnCoordinate, TurnFlags
    from protocore.runtime.turn_policies.longfile import LongFileConvergencePolicy

    async def seal(engine):  # noqa: ANN001 - the pin's callable
        if False:
            yield None

    async def drive(engine):  # noqa: ANN001 - the pin's callable
        for i in range(20):
            yield _event("state_changed", step=i)
        yield False

    async def go():
        policy = LongFileConvergencePolicy(seal=seal, drive=drive)
        turn = TurnContext(engine=Engine(), flags=TurnFlags(assistant_message_idx=1),
                           coordinate=TurnCoordinate.turn_end)
        return [evt.payload["step"] async for evt in policy.apply(turn)]

    steps, entries = _on_the_runtime(go)
    assert steps == list(range(20))
    assert entries == 0, "a worker took the GIL"


def test_a_host_event_list_parked_on_the_runtime_takes_no_gil_on_a_worker() -> None:
    from protocore.runtime.turn_policies import sibling_walk

    def park(engine, call_id, event=None):  # noqa: ANN001 - the pin's callable
        return ("wait", call_id)

    async def go():
        events = [_event("state_changed", step=i) for i in range(5)]
        parked: list = []
        engine = Engine()
        gen = sibling_walk.park_deferred_hold(engine, "c1", events, park=park, parked=parked)
        steps = [evt.payload.get("step") async for evt in gen]
        return steps, parked, engine.persisted

    seen, entries = _on_the_runtime(go)
    assert seen == ([0, 1, 2, 3, 4], [("wait", "c1")], 1)
    assert entries == 0, "a worker took the GIL"


def test_a_bad_event_in_a_parked_list_fails_without_a_worker_taking_the_gil() -> None:
    from protocore.runtime.turn_policies import sibling_walk

    def park(engine, call_id, event=None):  # noqa: ANN001 - the pin's callable
        return ("wait", call_id)

    async def go():
        gen = sibling_walk.park_deferred_hold(Engine(), "c1", [object()], park=park, parked=[])
        try:
            async for _ in gen:
                pass
        except Exception as error:  # noqa: BLE001 - the answer is the error
            return type(error).__name__
        return None

    raised, entries = _on_the_runtime(go)
    assert raised is not None
    assert entries == 0, "a worker took the GIL"


def test_commit_usage_takes_no_gil_for_its_default_counts() -> None:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.correctness_bind import commit_usage

    engine = SimpleNamespace(config=SimpleNamespace(run_id="r", rc=LoopConstants(usage_ledger_enabled=False)))
    enters = getattr(_native, "_py_enters", None)
    assert enters is not None, "the build counts no entries of the calling thread"
    before = enters()
    assert commit_usage(engine, kind="inference", success=True) is None
    assert enters() == before


def _deep_engine():
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import Message, MessageRole, TextBlock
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
    llm.queue_response(text="answer")
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m", run_mode="deep",
                                 rc=LoopConstants(model_context_window=8192)),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    return engine, Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])


PLAN = {"plan": ["look", "answer"], "next_tool": "none", "task_complete": False}


def _strategy_steps(engine) -> list:  # noqa: ANN001 - the host's engine
    """What a host does with the Deep strategy's steps on its engine."""
    from protocore.runtime.loop_strategies import DeepStrategy

    strategy = DeepStrategy()
    DeepStrategy._record_plan_usage(engine, {"input_tokens": 3, "output_tokens": 2})
    payload = strategy._reasoning_step_payload(engine, PLAN)
    strategy._append_plan_turn(engine, PLAN)
    reasoning = DeepStrategy._plan_turn_reasoning(engine, PLAN)
    return [sorted(payload), reasoning, len(engine.history)]


def test_a_turn_with_the_deep_loop_strategy_on_the_runtime_takes_no_gil_on_a_worker() -> None:
    """A deep-mode turn, its plan step and the strategy's steps a host calls in
    the middle of it, every drive polled by the runtime's workers."""
    from protocore.runtime.loop_strategies import DeepStrategy

    async def go():
        engine, user = _deep_engine()
        seen = [evt.type.value async for evt in engine.run(user)]
        plan = [evt.type.value async for evt in DeepStrategy().prepare_turn(
            engine, engine.context_manager.build_context(history=list(engine.history), tools=[],
                                                         system_prompt_sections=[]))]
        return seen, plan, _strategy_steps(engine)

    (seen, _plan, steps), entries = _on_the_runtime(go)
    assert seen[-1] == "message_stop"
    assert steps[2] >= 2
    assert entries == 0, "a worker took the GIL"


def test_the_deep_strategys_steps_take_no_gil_where_the_caller_holds_it() -> None:
    """Called from Python, the strategy's steps work on the GIL their caller
    holds: the calling thread enters the interpreter not once."""
    enters = getattr(_native, "_py_enters", None)
    assert enters is not None, "the build counts no entries of the calling thread"
    engine, _ = _deep_engine()
    before = enters()
    steps = _strategy_steps(engine)
    assert enters() == before, f"{enters() - before} entries into the interpreter"
    assert steps[0] == sorted(["turn_id", "plan", "next_tool", "task_complete"])
