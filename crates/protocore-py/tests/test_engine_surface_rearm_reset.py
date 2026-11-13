# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the engine keeps beside its state and the pin's re-arm starts over
(`Home::Engine` of `engine_surface_rearm_inventory.rs`): the binding's re-arm
starts each over, on the wheel."""
from __future__ import annotations

from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="k",
            rc=LoopConstants(),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _spend(engine: QueryEngine) -> None:
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)


def _spent_and_rearmed(engine: QueryEngine) -> None:
    _spend(engine)
    engine.rearm()


def test_the_stop_flag_is_lowered() -> None:
    engine = _engine()
    engine._stop_requested.set()
    _spent_and_rearmed(engine)
    assert not engine._stop_requested.is_set()


def test_the_current_turn_task_is_cleared() -> None:
    engine = _engine()
    assert engine._current_turn_task is None
    _spent_and_rearmed(engine)
    assert engine._current_turn_task is None


def test_a_held_pending_rules_value_is_let_go() -> None:
    engine = _engine()
    fresh = engine._pending_rules_activated
    _spend(engine)
    engine._pending_rules_activated = ["docs/AGENTS.md"]
    assert engine._pending_rules_activated == ["docs/AGENTS.md"]
    engine.rearm()
    assert engine._pending_rules_activated == fresh == []


def test_a_held_delivery_gate_is_let_go() -> None:
    engine = _engine()
    built = engine._candidate_delivery_gate
    other = object()
    _spend(engine)
    engine._candidate_delivery_gate = other
    assert engine._candidate_delivery_gate is other
    engine.rearm()
    assert engine._candidate_delivery_gate is not other
    assert engine._candidate_delivery_gate == built
