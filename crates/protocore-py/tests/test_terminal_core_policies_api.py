# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``_CORE_TURN_POLICIES`` is the reference's ``TurnPolicyRegistry``.

Its policies are the policy classes over the module's own functions, in the
core's order, so a host reads ``policies``, asks ``at(coordinate)`` and merges
its own set in with ``merged_with``. A policy of the set that is applied as it
was built runs as the crate's policy of its name; one whose callable the host
replaced runs the replacement, as on the pin.
"""
from __future__ import annotations

from typing import Any

from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective, TurnFlags
from protocore.runtime.events import EventType, TurnEvent
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query import _CORE_TURN_POLICIES, _effective_policies, _turn_at
from protocore.runtime.turn_policies import TURN_POLICY_ORDER, TurnPolicyRegistry


def _engine() -> Any:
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

    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m", rc=LoopConstants()),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


class _Cancel:
    name = "cancellation"
    coordinates = frozenset({TurnCoordinate.cancel_checkpoint})

    async def apply(self, turn: Any) -> Any:
        yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"by": "host"})
        turn.outcome.directive = TurnDirective.end_turn


def test_the_core_set_is_a_registry_in_the_cores_order() -> None:
    assert isinstance(_CORE_TURN_POLICIES, TurnPolicyRegistry)
    assert sorted(p.name for p in _CORE_TURN_POLICIES.policies) == sorted(TURN_POLICY_ORDER)
    assert [p.name for p in _CORE_TURN_POLICIES.at(TurnCoordinate.cancel_checkpoint)] == ["cancellation"]


def test_the_set_is_built_over_the_modules_functions() -> None:
    from protocore.runtime import query

    (cancellation,) = _CORE_TURN_POLICIES.at(TurnCoordinate.cancel_checkpoint)
    assert cancellation._teardown is query._emit_dispatch_cancel_teardown


def test_a_host_set_merges_in_by_name() -> None:
    engine = _engine()
    mine = _Cancel()
    engine.turn_policies = TurnPolicyRegistry([mine])
    merged = _effective_policies(engine)
    assert merged.at(TurnCoordinate.cancel_checkpoint) == (mine,)
    kept = [p for p in merged.policies if p.name != "cancellation"]
    assert kept == [p for p in _CORE_TURN_POLICIES.policies if p.name != "cancellation"]


async def test_a_core_policy_applied_as_built_is_the_cores() -> None:
    engine = _engine()
    engine.transition_to(LoopState.RUNNING)
    engine.stop()
    (cancellation,) = _CORE_TURN_POLICIES.at(TurnCoordinate.cancel_checkpoint)
    turn = _turn_at(engine, TurnFlags(), TurnCoordinate.cancel_checkpoint)
    events = [event async for event in cancellation.apply(turn)]
    assert [e.type for e in events] == [EventType.STATE_CHANGED, EventType.MESSAGE_STOP]
    # The policy's events as the reference's generator yields them, not
    # stamped with the run's outcome.
    assert "outcome" not in events[-1].payload
    assert turn.outcome.directive is TurnDirective.end_turn
    assert engine.state is LoopState.CANCELLED


async def test_a_replaced_callable_of_a_core_policy_is_the_one_called() -> None:
    engine = _engine()
    engine.transition_to(LoopState.RUNNING)
    engine.stop()
    (cancellation,) = _CORE_TURN_POLICIES.at(TurnCoordinate.cancel_checkpoint)
    kept = cancellation._teardown

    async def teardown(_engine: Any) -> Any:
        yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"by": "host"})

    cancellation._teardown = teardown
    try:
        turn = _turn_at(engine, TurnFlags(), TurnCoordinate.cancel_checkpoint)
        events = [event async for event in _CORE_TURN_POLICIES.apply(turn)]
    finally:
        cancellation._teardown = kept
    assert [e.payload for e in events] == [{"by": "host"}]
    assert engine.state is LoopState.RUNNING


async def test_the_merged_set_installed_on_the_engine_runs_a_turn() -> None:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    engine = _engine()
    engine.turn_policies = _effective_policies(engine)
    engine.llm.queue_response(text="ok")
    events = [e async for e in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]))]
    assert events[-1].payload["outcome"] == "completed"
