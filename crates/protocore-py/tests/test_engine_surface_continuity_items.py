# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The records of the continuity lists the pin changes in place: a
``UsageRow``, ``Lane`` or ``Span`` an engine's list holds is the engine's
record, and a container inside a record read out of a list is refused a
change in place rather than losing it, on the wheel."""
from __future__ import annotations

import pytest

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.lanes import Lane, mark_diverged, release_lane
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.telemetry import Span, mark_recovery
from protocore.runtime.usage_ledger import UsageRow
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


def _lane(lane_id: str = "main") -> Lane:
    return Lane(lane_id=lane_id, cursor=0, model="m", toolset=("Read",))


def _row(seq: int = 1) -> UsageRow:
    return UsageRow(
        seq=seq, kind="inference", run_id="r", operation_id=None,
        input_tokens=3, output_tokens=4, success=True,
    )


def _rearm(engine: QueryEngine) -> None:
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()


def test_a_record_put_into_the_list_is_the_engines_record() -> None:
    engine = _engine()
    lane = _lane()
    engine.lanes.append(lane)
    assert engine.lanes[0] is lane
    lane.cursor = 5
    lane.locked_by = "reviewer"
    saved = engine.snapshot()["lanes"][0]
    assert (saved["cursor"], saved["locked_by"]) == (5, "reviewer")


def test_a_record_read_out_of_the_list_is_the_engines_record() -> None:
    engine = _engine()
    engine.usage_rows = [_row(1), _row(2)]
    second = engine.usage_rows[1]
    assert engine.usage_rows[1] is second
    second.success = False
    assert [row["success"] for row in engine.snapshot()["usage_rows"]] == [True, False]


def test_the_pins_lane_functions_change_the_engines_lanes() -> None:
    engine = _engine()
    engine.lanes.extend([_lane("main"), _lane("review")])
    mark_diverged(engine.lanes, "review")
    release_lane(engine.lanes, "main", "nobody")
    assert [lane["diverged"] for lane in engine.snapshot()["lanes"]] == [False, True]


def test_a_record_alias_outlives_a_rearm() -> None:
    engine = _engine()
    engine.lanes.append(_lane())
    lane = engine.lanes[0]
    _rearm(engine)
    lane.locked_by = "after"
    assert engine.snapshot()["lanes"][0]["locked_by"] == "after"
    assert engine.lanes[0] is lane


def test_a_value_the_record_cannot_hold_is_refused_and_not_kept() -> None:
    engine = _engine()
    engine.usage_rows.append(_row())
    row = engine.usage_rows[0]
    with pytest.raises(rs.UnbuiltError, match="usage_rows"):
        row.seq = "one"
    assert row.seq == 1
    assert engine.snapshot()["usage_rows"][0]["seq"] == 1


def test_a_record_the_list_lets_go_of_keeps_what_it_was() -> None:
    engine = _engine()
    engine.spans.append(Span(name="tool", attributes={"tool": "Read"}))
    span = engine.spans[0]
    engine.spans.remove(span)
    assert engine.snapshot()["spans"] == []
    assert (span.name, span.attributes) == ("tool", {"tool": "Read"})
    span.attributes["after"] = True
    span.name = "compact"
    assert engine.snapshot()["spans"] == []
    assert span.attributes == {"tool": "Read", "after": True}


def test_one_record_twice_in_a_list_is_written_at_both_places() -> None:
    engine = _engine()
    lane = _lane()
    engine.lanes.extend([lane, lane])
    lane.cursor = 7
    assert [item["cursor"] for item in engine.snapshot()["lanes"]] == [7, 7]


def test_a_container_inside_a_record_refuses_a_change_in_place() -> None:
    engine = _engine()
    engine.profile_audit.append({"actor": "old", "changes": ["a"]})
    with pytest.raises(rs.UnbuiltError, match="profile_audit"):
        engine.profile_audit[0]["actor"] = "new"
    with pytest.raises(rs.UnbuiltError, match="profile_audit"):
        engine.profile_audit[0]["changes"].append("b")
    assert engine.snapshot()["profile_audit"] == [{"actor": "old", "changes": ["a"]}]
    row = dict(engine.profile_audit[0])
    row["actor"] = "new"
    engine.profile_audit[0] = row
    assert engine.snapshot()["profile_audit"][0]["actor"] == "new"
    engine.spans.append(Span(name="tool", attributes={"tool": "Read"}))
    with pytest.raises(rs.UnbuiltError, match="attributes"):
        mark_recovery(engine.spans[0], intent_id="op_1")
    engine.spans[0].attributes = {**engine.spans[0].attributes, "recovery": True}
    assert engine.snapshot()["spans"][0]["attributes"] == {"tool": "Read", "recovery": True}
