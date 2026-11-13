# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``engine.open_intents``: a live list over the crate engine's records, whose
items are the very records the host put in, on the wheel."""
from __future__ import annotations

import pytest

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.intent import (
    DISPATCHED,
    SETTLED,
    commit_intent,
    find_intent,
    settle_intent,
)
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


def _record(engine: QueryEngine, call_id: str = "w1"):
    return commit_intent(
        tool_name="Write", tool_call_id=call_id, rc=engine.config.rc, arguments={"p": 1}
    )


def _snapshot_states(engine: QueryEngine) -> list[str]:
    return [f"{item['tool_call_id']}:{item['state']}" for item in engine.snapshot()["open_intents"]]


def test_an_appended_record_is_the_engines_record() -> None:
    engine = _engine()
    assert engine.open_intents == []
    assert engine.open_intents is engine.open_intents
    record = _record(engine)
    engine.open_intents.append(record)
    assert engine.open_intents[0] is record
    assert find_intent(engine.open_intents, "w1") is record
    assert _snapshot_states(engine) == [f"w1:{DISPATCHED}"]


def test_a_record_settled_in_place_is_settled_in_the_engine() -> None:
    engine = _engine()
    record = _record(engine)
    engine.open_intents.append(record)
    settle_intent(record, result="written")
    assert _snapshot_states(engine) == [f"w1:{SETTLED}"]
    assert engine.snapshot()["open_intents"][0]["result"] == "written"


def test_a_record_the_engine_changes_shows_the_change() -> None:
    engine = _engine()
    record = _record(engine)
    engine.open_intents = [record]
    engine.mark_pending_approval("w1", tool_name="Write")
    assert record.state == "PENDING_APPROVAL"


def test_a_record_that_left_the_list_is_the_engines_no_more() -> None:
    engine = _engine()
    record = _record(engine)
    engine.open_intents.append(record)
    engine.open_intents.remove(record)
    assert engine.open_intents == []
    settle_intent(record, result="late")
    assert engine.snapshot()["open_intents"] == []
    assert record.result == "late"


def test_list_operations_write_the_state() -> None:
    engine = _engine()
    first, second = _record(engine, "a"), _record(engine, "b")
    engine.open_intents.extend([first, second])
    assert len(engine.open_intents) == 2
    assert engine.open_intents.pop(0) is first
    engine.open_intents.insert(0, first)
    assert [r.tool_call_id for r in engine.open_intents] == ["a", "b"]
    del engine.open_intents[1]
    assert _snapshot_states(engine) == [f"a:{DISPATCHED}"]
    engine.open_intents.clear()
    assert not engine.open_intents


def test_what_the_state_cannot_hold_is_refused_loudly() -> None:
    engine = _engine()
    # An item that is not a record: the list is held as the host made it,
    # and the turn, which reads the records, is refused until it goes.
    engine.open_intents.append({"tool_call_id": "x"})
    assert engine.open_intents == [{"tool_call_id": "x"}]
    with pytest.raises(rs.UnbuiltError, match="open_intents"):
        engine.snapshot()
    del engine.open_intents
    assert engine.open_intents == []
    record = _record(engine)
    engine.open_intents.append(record)
    with pytest.raises(rs.UnbuiltError):
        record.state = 3
    assert _snapshot_states(engine) == [f"w1:{DISPATCHED}"]


def test_the_list_survives_a_rearm_as_the_same_object() -> None:
    engine = _engine()
    held = engine.open_intents
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    assert engine.open_intents is held


def test_a_change_inside_the_reserved_ids_is_refused_not_lost() -> None:
    engine = _engine()
    record = _record(engine)
    engine.open_intents.append(record)
    before = list(record.reserved_result_ids)
    with pytest.raises(rs.UnbuiltError, match="reserved_result_ids"):
        record.reserved_result_ids.append("result-1")
    assert engine.snapshot()["open_intents"][0]["reserved_result_ids"] == before
    record.reserved_result_ids = [*record.reserved_result_ids, "result-1"]
    assert engine.snapshot()["open_intents"][0]["reserved_result_ids"] == [*before, "result-1"]
    # A record the list let go of has a list of its own again.
    engine.open_intents.remove(record)
    record.reserved_result_ids.append("result-2")
    assert record.reserved_result_ids == [*before, "result-1", "result-2"]


def test_a_record_of_another_engine_is_refused_loudly() -> None:
    first, second = _engine(), _engine()
    record = _record(first)
    first.open_intents.append(record)
    with pytest.raises(rs.UnbuiltError, match="another engine"):
        second.open_intents.append(record)
    assert second.open_intents == []
    settle_intent(record, result="written")
    assert _snapshot_states(first) == [f"w1:{SETTLED}"]
    # Out of the first engine's list, it may go into the second's.
    first.open_intents.remove(record)
    second.open_intents.append(record)
    assert second.open_intents[0] is record


def test_one_record_twice_in_the_list_is_settled_at_both_places() -> None:
    engine = _engine()
    record = _record(engine)
    engine.open_intents.extend([record, record])
    settle_intent(record, result="written")
    assert _snapshot_states(engine) == [f"w1:{SETTLED}", f"w1:{SETTLED}"]
