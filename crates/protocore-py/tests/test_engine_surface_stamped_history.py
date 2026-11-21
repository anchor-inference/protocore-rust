# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A history whose every message the host changed in place, as a store that labels its rows leaves it.

A host stamps each message it stored (``message.metadata.setdefault(...)``).
The engine then holds the stamped value of each (``engine/history.rs``, the
look). Assigning the history its own objects again shares the messages the
history holds for them instead of reading each one back from Python, and a
look compares a stamped message's blocks with those it was made over once,
not at every look. What the host changes later still reaches the engine.
"""
from __future__ import annotations

import gc
import weakref

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolResultBlock, ToolUseBlock
from protocore.runtime.query import run_has_final_answer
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
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=1_000_000),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _history(size: int) -> list[Message]:
    out: list[Message] = []
    for i in range(size):
        if i % 3 == 1:
            out.append(Message(role=MessageRole.assistant, content_blocks=[
                ToolUseBlock(tool_call_id=f"c{i}", name="Read", arguments_json="{}")]))
        elif i % 3 == 2:
            out.append(Message(role=MessageRole.tool, content_blocks=[
                ToolResultBlock(tool_call_id=f"c{i - 1}", content="line\n" * 50)]))
        else:
            out.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"m{i}")],
                               metadata={"k": i, "nested": {"a": [1, 2]}}))
    return out


def _needs(engine: QueryEngine, name: str):  # type: ignore[no-untyped-def]
    if getattr(engine.history, "_watched", None) is None:
        pytest.skip("needs a wheel built with rt-testing")
    return getattr(engine.history, name)


def _stamped(size: int) -> QueryEngine:
    engine = _engine()
    engine.history = _history(size)
    for message in engine.history:
        message.metadata.setdefault("host.run_id", "run-1")
    gc.collect()
    run_has_final_answer(engine)  # a native read: the look puts the stamped values in
    return engine


def _look(engine: QueryEngine) -> None:
    """Code of the host ran, then a native read of the history: the look comes first."""
    engine.turn_count  # noqa: B018
    run_has_final_answer(engine)


def _stored_metadata(engine: QueryEngine) -> list[dict]:
    return [m["metadata"] for m in engine.snapshot()["history"]]


def test_assigning_a_stamped_history_its_own_objects_shares_what_the_history_holds() -> None:
    engine = _stamped(60)
    allocations = _needs(engine, "_allocations")
    before = allocations()
    engine.history = [*engine.history, Message(role=MessageRole.user, content_blocks=[TextBlock(text="new")])]
    after = allocations()
    assert after[:60] == before, "the assignment read the stamped messages back into new allocations"
    run_has_final_answer(engine)
    assert allocations()[:60] == before
    assert all(m.get("host.run_id") == "run-1" for m in _stored_metadata(engine)[:60])


def test_a_change_after_the_assignment_still_reaches_the_engine() -> None:
    engine = _stamped(30)
    objects = list(engine.history)
    engine.history = [*objects]
    objects[0].metadata["later"] = 1
    objects[3].metadata.pop("host.run_id")
    objects[4].content_blocks[0].arguments_json  # noqa: B018 - a read changes nothing
    engine.history = [*engine.history]
    stored = _stored_metadata(engine)
    assert stored[0]["later"] == 1 and "host.run_id" not in stored[3]
    assert all(s.get("host.run_id") == "run-1" for i, s in enumerate(stored) if i != 3)
    objects[6].metadata["after_look"] = True
    assert _stored_metadata(engine)[6]["after_look"] is True


def test_a_look_compares_a_stamped_message_with_its_own_allocation_once() -> None:
    engine = _stamped(30)
    compares = _needs(engine, "_rest_compares")
    start = compares()
    for _ in range(5):
        engine.turn_count  # noqa: B018 - code of the host ran
        run_has_final_answer(engine)
    assert compares() - start <= 30, "every look compared every stamped message again"
    assert all(m.get("host.run_id") == "run-1" for m in _stored_metadata(engine))


def test_a_message_nothing_of_the_host_reaches_is_passed_by() -> None:
    engine = _stamped(30)
    sealed = _needs(engine, "_sealed")
    _look(engine)
    assert sealed() == 30
    assert all(m.get("host.run_id") == "run-1" for m in _stored_metadata(engine))


def test_reading_the_history_again_makes_every_message_looked_at() -> None:
    engine = _stamped(12)
    sealed = _needs(engine, "_sealed")
    _look(engine)
    message = engine.history[5]
    assert sealed() == 11
    message.metadata["later"] = 1
    del message
    _look(engine)
    assert _stored_metadata(engine)[5]["later"] == 1
    for message in list(engine.history):
        message.metadata["all"] = True
    _look(engine)
    assert all(m["all"] is True for m in _stored_metadata(engine))


def test_a_message_the_host_kept_is_looked_at() -> None:
    engine = _engine()
    engine.history = _history(9)
    kept = engine.history[3]
    for message in engine.history:
        message.metadata.setdefault("host.run_id", "run-1")
    _look(engine)
    _look(engine)
    kept.metadata["kept"] = 1
    _look(engine)
    assert _stored_metadata(engine)[3]["kept"] == 1


def test_a_container_the_host_kept_is_looked_at() -> None:
    engine = _engine()
    engine.history = _history(9)
    for message in engine.history:
        message.metadata.setdefault("host.run_id", "run-1")
    alias = engine.history[0].metadata
    _look(engine)
    _look(engine)
    alias["alias"] = 1
    _look(engine)
    assert _stored_metadata(engine)[0]["alias"] == 1


def test_a_message_reached_through_a_weak_reference_is_looked_at() -> None:
    engine = _engine()
    engine.history = _history(9)
    for message in engine.history:
        message.metadata.setdefault("host.run_id", "run-1")
    ref = weakref.ref(engine.history[2])
    keyed = weakref.WeakValueDictionary({"m": engine.history[4]})
    _look(engine)
    _look(engine)
    ref().metadata["weak"] = 1  # type: ignore[union-attr]
    keyed["m"].metadata["keyed"] = 1
    _look(engine)
    stored = _stored_metadata(engine)
    assert stored[2]["weak"] == 1 and stored[4]["keyed"] == 1


def test_a_message_reached_through_the_persisted_marker_is_looked_at() -> None:
    from protocore.runtime.history_persist import persist_history

    engine = _engine()
    engine.persist_history_delta = lambda eng, delta: None  # type: ignore[attr-defined]
    engine.history = _history(9)
    for message in engine.history:
        message.metadata.setdefault("host.run_id", "run-1")
    persist_history(engine)
    gc.collect()
    _look(engine)
    _look(engine)
    marker = engine.persisted_history_marker
    marker[1]().metadata["marked"] = 1
    del marker
    _look(engine)
    assert _stored_metadata(engine)[1]["marked"] == 1
    # The marker's tuple kept by the host keeps every message looked at.
    held = engine.persisted_history_marker
    _look(engine)
    _look(engine)
    held[7]().metadata["held"] = 1
    _look(engine)
    assert _stored_metadata(engine)[7]["held"] == 1


def test_a_hand_over_with_nothing_new_leaves_the_messages_passed_by() -> None:
    from protocore.runtime.history_persist import persist_history

    engine = _stamped(30)
    sealed = _needs(engine, "_sealed")
    handed: list = []
    engine.persist_history_delta = lambda eng, delta: handed.append(delta)
    persist_history(engine)  # the first hand-over: every message, to the store
    assert len(handed) == 1 and len(handed[0].history) == 30
    _look(engine)
    assert sealed() == 0, "the store still holds the messages it was handed"
    delta = handed.pop()
    delta.history[2].metadata["stored_as"] = "row-2"
    del delta
    _look(engine)
    assert _stored_metadata(engine)[2]["stored_as"] == "row-2"
    _look(engine)
    assert sealed() == 30
    # Nothing new since: the store is not called, and nothing of the host
    # was handed a message, so a look still passes every one by.
    persist_history(engine)
    assert not handed
    assert sealed() == 30
    _look(engine)
    assert sealed() == 30
