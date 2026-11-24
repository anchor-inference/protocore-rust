# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An engine attribute is one object until its value changes, the queues are
live lists, and a list item the state cannot hold is kept as the pin keeps
it, on the wheel."""
from __future__ import annotations

import pytest

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.loop_state import LoopState
from protocore.runtime.permission_widen import CommandGrant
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


def _spend_a_turn(engine: QueryEngine) -> None:
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)


_PRESERVED = (
    "_live_model_name",
    "last_observed_prompt_tokens",
    "_token_estimate_calibration_baseline",
    "_tool_rules_mark",
    "_tool_group_rules_given",
    "_pinned_tool_result_ids",
    "_steer_queue",
    "_queue_sync",
    "_exact_token_counts",
    "_last_request_manifest",
)


def test_a_preserved_attribute_is_the_same_object_after_a_rearm() -> None:
    engine = _engine()
    engine._live_model_name = "some-other-model"
    engine.last_observed_prompt_tokens = 4_321
    engine._steer_queue.append({"text": "look left"})
    before = {name: getattr(engine, name) for name in _PRESERVED}
    _spend_a_turn(engine)
    engine.rearm()
    assert [name for name in _PRESERVED if getattr(engine, name) is not before[name]] == []


def test_a_changed_value_reads_as_a_new_object() -> None:
    engine = _engine()
    engine.last_observed_prompt_tokens = 4_321
    first = engine.last_observed_prompt_tokens
    assert engine.last_observed_prompt_tokens is first
    engine.last_observed_prompt_tokens = 9_876
    assert engine.last_observed_prompt_tokens == 9_876
    assert engine.last_observed_prompt_tokens is not first
    cache = engine._exact_token_counts
    engine._exact_token_counts = cache
    assert engine._exact_token_counts is cache


def test_a_queue_is_a_live_list_of_the_engine() -> None:
    engine = _engine()
    queue = engine._steer_queue
    queue.append({"text": "look left"})
    assert engine._steer_queue is queue
    assert engine.snapshot()["steer_queue"] == [{"text": "look left"}]
    # An entry the native queue cannot hold: the list is held as the host
    # made it, and the turn, which reads the queue, is refused.
    other = object()
    queue.append(other)
    assert engine._steer_queue[-1] is other
    with pytest.raises(rs.UnbuiltError, match="_steer_queue"):
        engine.snapshot()
    # The pin's `del` removes the attribute; assigning it again restores it.
    del engine._steer_queue
    with pytest.raises(AttributeError):
        engine._steer_queue
    engine._steer_queue = [{"text": "look left"}]
    assert engine._steer_queue == [{"text": "look left"}]
    assert engine.snapshot()["steer_queue"] == [{"text": "look left"}]


def test_a_record_item_the_state_cannot_hold_refuses_only_the_snapshot() -> None:
    engine = _engine()
    engine.lanes.append("main")
    held = engine.lanes
    assert held == ["main"]
    assert engine.lanes is held
    with pytest.raises(rs.UnbuiltError, match="lanes"):
        engine.snapshot()
    # The turn does not read the lanes: the engine is otherwise usable.
    _spend_a_turn(engine)
    engine.rearm()
    assert engine.lanes is held
    del engine.lanes
    assert engine.lanes == []
    assert isinstance(engine.snapshot(), dict)


def test_a_record_the_state_holds_travels_in_the_snapshot() -> None:
    engine = _engine()
    engine.session_grants.append(CommandGrant("program", "git"))
    assert engine.snapshot()["session_grants"] == [{"kind": "program", "value": "git"}]
    engine.session_grants.clear()
    assert engine.snapshot()["session_grants"] == []


def test_the_request_manifest_changed_in_place_is_refused_not_lost() -> None:
    # The engine keeps the manifest's reference as typed state and replaces
    # it with each request: the dict it reads as is the engine's value, so a
    # change in place is refused loudly, and a changed copy assigned is what
    # the engine reads and carries.
    engine = _engine()
    engine._last_request_manifest = {"manifest_id": "old", "attempt_id": "a-1"}
    saved = engine._last_request_manifest
    with pytest.raises(rs.UnbuiltError, match="_last_request_manifest"):
        saved["manifest_id"] = "new"
    with pytest.raises(rs.UnbuiltError, match="_last_request_manifest"):
        saved.update(manifest_id="new")
    assert engine._last_request_manifest["manifest_id"] == "old"
    assert engine._last_request_manifest is saved
    engine._last_request_manifest = {**saved, "manifest_id": "new"}
    assert engine._last_request_manifest == {"manifest_id": "new", "attempt_id": "a-1"}
    _spend_a_turn(engine)
    engine.rearm()
    assert engine._last_request_manifest["manifest_id"] == "new"
    copied = dict(engine._last_request_manifest)
    copied["manifest_id"] = "edited"
    assert type(copied) is dict
