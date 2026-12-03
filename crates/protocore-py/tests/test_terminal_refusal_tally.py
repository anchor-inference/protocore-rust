# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The refused-call tally, the breaker's trip lengths and the run-disabled
refusal as engine attributes and module functions of the wheel."""
from __future__ import annotations

import asyncio
from typing import Any

import pytest
from pydantic import ValidationError

from protocore.contracts.run import IRunRefusedCallCounter
from protocore.contracts.run_state import RunScopedState
from protocore.contracts.runtime_constants import LoopConstants, override_text
from protocore.contracts.tool_registry import ToolVisibilityPolicy
from protocore.contracts.tools import ToolContext
from protocore.contracts.types import ToolCall
from protocore.runtime import soft_stop
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query import (
    _count_refused_tool_call,
    _report_refused_tool_calls,
    _terminal_only_blocks,
    _terminal_only_error_message,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.tool_permission import _run_disabled_reason
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(**config: Any) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="k",
            rc=config.pop("rc", LoopConstants()),
            **config,
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


class _Tally:
    def __init__(self, *, fail: bool = False) -> None:
        self.calls: list[tuple[str, int]] = []
        self.fail = fail

    async def increment_refused_tool_calls_count(self, run_id: str, by: int = 1) -> None:
        self.calls.append((run_id, by))
        if self.fail:
            raise RuntimeError("the counter is down")


def _call(call_id: str, name: str) -> ToolCall:
    return ToolCall(id=call_id, name=name, arguments={})


def test_a_counter_with_the_method_is_the_contract() -> None:
    assert isinstance(_Tally(), IRunRefusedCallCounter)
    assert not isinstance(object(), IRunRefusedCallCounter)


def test_the_run_state_carries_the_counter_between_the_error_counter_and_the_band() -> None:
    state = RunScopedState()
    assert state.refused_call_counter is None
    tally = _Tally()
    state.refused_call_counter = tally
    assert state.refused_call_counter is tally


def test_the_tally_attributes_are_live_and_in_the_snapshot() -> None:
    engine = _engine()
    assert engine._refused_tool_call_ids == set()
    assert engine._refused_calls_unreported == 0
    assert engine._circuit_breaker_trip_caps == {}
    engine._refused_tool_call_ids.add("c1")
    engine._refused_calls_unreported = 1
    engine._circuit_breaker_trip_caps["Read"] = 4
    assert engine.refused_tool_calls_count == 1
    assert engine._circuit_breaker_trip_caps == {"Read": 4}
    assert isinstance(engine._circuit_breaker_trip_caps, dict)
    snapshot = engine.snapshot()
    assert snapshot["refused_tool_call_ids"] == ["c1"]
    assert snapshot["circuit_breaker_trip_caps"] == {"Read": 4}
    with pytest.raises(TypeError):
        engine._circuit_breaker_trip_caps["Read"] = True
    del engine._circuit_breaker_trip_caps["Read"]
    assert engine._circuit_breaker_trip_caps == {}


def test_a_refused_call_is_counted_once_and_reported_after() -> None:
    engine = _engine(expected_terminal_tool="Done")
    tally = _Tally()
    engine.run_state.refused_call_counter = tally
    soft_stop.enter(engine, cause_name=soft_stop.CAUSE_TOOL_CALL_BUDGET)
    engine._terminal_only_active = False
    assert _terminal_only_blocks(engine, _call("a", "Read"))
    assert not _terminal_only_blocks(engine, _call("b", "Done"))
    for _ in range(2):
        _count_refused_tool_call(engine, _call("a", "Read"))
    assert engine.refused_tool_calls_count == 1
    asyncio.run(_report_refused_tool_calls(engine))
    asyncio.run(_report_refused_tool_calls(engine))
    assert tally.calls == [("r", 1)]


def test_a_counter_that_raises_does_not_reach_the_run() -> None:
    engine = _engine(expected_terminal_tool="Done")
    tally = _Tally(fail=True)
    engine.run_state.refused_call_counter = tally
    _count_refused_tool_call(engine, _call("a", "Read"))
    asyncio.run(_report_refused_tool_calls(engine))
    assert tally.calls == [("r", 1)]
    assert engine._refused_calls_unreported == 0


def test_the_refusal_names_the_bound_and_each_text_is_a_constant() -> None:
    engine = _engine(
        expected_terminal_tool="Done",
        rc=LoopConstants(soft_stop_refusal_reason_max_turns="out of rounds"),
    )
    soft_stop.enter(engine, cause_name=soft_stop.CAUSE_MAX_TURNS)
    assert _terminal_only_error_message(engine, "Read") == (
        "tool 'Read' execution blocked: [terminal-only mode: out of rounds — "
        "call Done now with your best-evidence answer]"
    )
    bare = _engine()
    soft_stop.enter(bare, cause_name=soft_stop.CAUSE_DEADLINE)
    assert soft_stop.refusal_message(bare, "Read", None) == (
        "tool 'Read' execution blocked: [the run is finishing (wall-clock deadline "
        "reached) and no tools remain — answer now, in plain text, with what you "
        "have already gathered]"
    )
    assert set(soft_stop.CAUSE_REFUSAL_REASONS) == set(soft_stop.CAUSES)
    with pytest.raises(TypeError):
        soft_stop.CAUSE_REFUSAL_REASONS["deadline"] = "x"  # type: ignore[index]


def test_override_text_takes_a_blank_for_the_default() -> None:
    default = LoopConstants.model_fields["soft_stop_refusal_text"].default
    for blank in ("", "  \n\t "):
        rc = LoopConstants(soft_stop_refusal_text=blank)
        assert override_text(rc, "soft_stop_refusal_text") == default
    assert override_text(None, "tool_disabled_refusal_text").startswith("tool '")
    with pytest.raises(KeyError):
        override_text(None, "no_such_text")


def test_a_run_disabled_tool_is_one_the_policy_blocks() -> None:
    with pytest.raises(ValidationError, match="not blocked"):
        ToolVisibilityPolicy(run_disabled={"Sense": 3})
    policy = ToolVisibilityPolicy(blocked={"A", "B", "Tenant"}, run_disabled={"A": 3, "B": None})
    restored = ToolVisibilityPolicy.model_validate_json(policy.model_dump_json())
    assert restored == policy
    assert restored.run_disabled == {"A": 3, "B": None}
    assert list(policy.model_dump()) == ["visible", "blocked", "run_disabled", "pinned", "forced_pinned"]


def test_the_effective_policy_separates_the_breakers_tools_from_the_tenants() -> None:
    engine = _engine(
        tool_visibility_policy=ToolVisibilityPolicy(blocked={"Tenant"}, run_disabled={"Tenant": 7})
    )
    engine._circuit_broken_tools.update({"Broken", "Tenant"})
    engine._circuit_breaker_trip_caps["Broken"] = 4
    policy = engine.effective_tool_policy
    assert policy.blocked == {"Tenant", "Broken"}
    assert policy.run_disabled == {"Broken": 4}


def test_the_disabled_reason_quotes_the_recorded_streak() -> None:
    state = RunScopedState()
    state.rc = LoopConstants(max_consecutive_tool_errors=9)
    ctx = ToolContext(run_id="r", tenant_id="t", session_id="s", run_state=state)
    assert _run_disabled_reason("PageReader", 5, ctx) == (
        "tool 'PageReader' is disabled for the rest of this run after 5 consecutive failures"
    )
    assert _run_disabled_reason("PageReader", None, ctx) == (
        "tool 'PageReader' is disabled for the rest of this run after repeated failures"
    )
    bare = ToolContext(run_id="r", tenant_id="t", session_id="s", run_state=None)
    assert _run_disabled_reason("PageReader", 3, bare).endswith("after 3 consecutive failures")


def test_a_rearm_empties_the_tally() -> None:
    engine = _engine()
    engine._refused_tool_call_ids.add("c1")
    engine._circuit_breaker_trip_caps["Read"] = 3
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    assert engine._refused_tool_call_ids == set()
    assert engine._circuit_breaker_trip_caps == {}
