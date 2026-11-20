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
    run_has_final_answer(engine)  # a native read: the look puts the stamped values in
    return engine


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
