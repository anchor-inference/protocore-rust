# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The engine's live controls, usage and result sets on the wheel.

``apply_live_controls`` writes what the next provider call reads;
``total_usage`` is one object per engine whose counters the turn and the host
share; ``_pinned_tool_result_ids`` is a set over the engine's own.
"""
from __future__ import annotations

import pytest

from test_policies_engine_state import _engine


def test_a_live_effort_is_what_the_engine_runs_at() -> None:
    engine = _engine()
    base = engine.effective_reasoning_effort
    engine.apply_live_controls(reasoning_effort="high")
    assert engine.effective_reasoning_effort == "high"
    assert engine._live_reasoning_effort == "high"
    assert base != "" and engine.config.reasoning_effort == base


def test_an_unknown_effort_is_refused_and_changes_nothing() -> None:
    engine = _engine()
    before = engine.effective_reasoning_effort
    with pytest.raises(ValueError, match="invalid_reasoning_effort"):
        engine.apply_live_controls(reasoning_effort="extreme")
    assert engine.effective_reasoning_effort == before


def test_the_controls_are_keyword_only() -> None:
    with pytest.raises(TypeError):
        _engine().apply_live_controls("model")


def test_a_live_model_is_accepted() -> None:
    _engine().apply_live_controls(model_name="other")


def test_total_usage_is_one_object_the_host_may_change() -> None:
    engine = _engine()
    usage = engine.total_usage
    assert engine.total_usage is usage
    assert usage.input_tokens == 0
    usage.add(input_tokens=5, output_tokens=2)
    assert engine.total_usage.input_tokens == 5
    assert engine.total_usage.output_tokens == 2


def test_the_pinned_set_is_live() -> None:
    engine = _engine()
    engine._pinned_tool_result_ids.add("abc")
    assert "abc" in engine._pinned_tool_result_ids
    assert len(engine._pinned_tool_result_ids) == 1
    engine._pinned_tool_result_ids.discard("abc")
    assert "abc" not in engine._pinned_tool_result_ids


def test_the_trimmed_set_is_assigned_whole_and_read_as_frozen() -> None:
    engine = _engine()
    engine._trimmed_tool_result_ids = frozenset({"def"})
    assert engine._trimmed_tool_result_ids == frozenset({"def"})
    assert engine.trimmed_tool_result_ids == frozenset({"def"})


def test_the_history_snapshot_is_a_tuple_of_the_history() -> None:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    engine = _engine()
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    engine.history.append(message)
    snap = engine.history_snapshot()
    assert isinstance(snap, tuple) and snap[0] is message
    engine.history.append(message)
    assert len(snap) == 1


def test_the_default_tool_policy_blocks_nothing_the_rc_does_not() -> None:
    policy = _engine().effective_tool_policy
    assert policy.blocked == frozenset() or not policy.blocked


def test_effort_request_is_the_frozen_dataclass() -> None:
    import dataclasses

    from protocore.contracts.reasoning_effort import EffortRequest

    request = EffortRequest(
        tenant_id="t", run_id="r", session_id="s", turn_id="r:turn-1",
        model="m", message=None, base_effort="medium",
    )
    assert request.base_effort == "medium"
    with pytest.raises(dataclasses.FrozenInstanceError):
        request.model = "other"  # type: ignore[misc]
