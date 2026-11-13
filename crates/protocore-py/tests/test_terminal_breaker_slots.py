# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The repeated-error breaker's per-run state as engine attributes over the
crate's round slot, on the wheel."""
from __future__ import annotations

import pytest

import protocore._rs as rs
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


def test_the_streak_is_what_the_snapshot_carries() -> None:
    engine = _engine()
    assert engine._circuit_breaker_streak is None
    streak = {"tool_name": "Read", "error_class": "ToolInvocationError", "count": 2}
    engine._circuit_breaker_streak = streak
    assert engine._circuit_breaker_streak == streak
    assert engine.snapshot()["circuit_breaker_streak"] == streak
    engine._circuit_breaker_streak = None
    assert engine.snapshot()["circuit_breaker_streak"] is None
    engine._circuit_breaker_streak = ["Read"]
    with pytest.raises(rs.UnbuiltError, match="_circuit_breaker_streak"):
        engine.snapshot()
    del engine._circuit_breaker_streak
    assert engine._circuit_breaker_streak is None


def test_the_notified_latch_is_a_live_set_a_rearm_empties() -> None:
    engine = _engine()
    assert engine._circuit_breaker_notified_tools == set()
    engine._circuit_breaker_notified_tools.add("Read")
    assert engine._circuit_breaker_notified_tools == {"Read"}
    assert engine.snapshot()["circuit_breaker_notified_tools"] == ["Read"]
    engine._circuit_breaker_notified_tools = {"Write"}
    assert "Write" in engine._circuit_breaker_notified_tools
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    assert engine._circuit_breaker_notified_tools == set()
