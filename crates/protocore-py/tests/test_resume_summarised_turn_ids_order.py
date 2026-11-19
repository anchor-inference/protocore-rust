# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``snapshot()["compaction"]["summarised_turn_ids"]`` in the pin's order.

The pin lists its ``set`` (``list(self.compaction_state.summarised_turn_ids)``,
``query_engine.py:3222``): the interpreter's iteration order, which follows the
string hash. The engine keeps the ids in the order they were summarised and the
snapshot lists a ``set`` made of them in that order, so the list is the one the
pin's set gives in this process. The same test passes on the pin.
"""
from __future__ import annotations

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


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 rc=LoopConstants()),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_the_ids_are_listed_as_the_pin_s_set_lists_them() -> None:
    ids = [f"turn-{n:03d}-anchor" for n in (17, 3, 40, 1, 25, 9, 33, 12, 7, 28, 5, 19, 2, 36, 11)]
    engine = _engine()
    expected: set[str] = set()
    for item in ids:
        engine.compaction_state.summarised_turn_ids.add(item)
        expected.add(item)
    listed = engine.snapshot()["compaction"]["summarised_turn_ids"]
    assert listed == list(expected)
    assert sorted(listed) == sorted(ids)


class _RecordingStream(InMemoryEventStream):
    """A Python stream of the host: every event the turn hands it."""

    def __init__(self) -> None:
        super().__init__()
        self.handed: list = []

    async def emit(self, event) -> None:
        self.handed.append(event)
        await super().emit(event)


def _turn_with_ids(stream) -> tuple[QueryEngine, set[str]]:
    import asyncio

    from protocore.contracts.types import Message, MessageRole, TextBlock

    llm = InMemoryLLMProvider()
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 rc=LoopConstants()),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=stream,
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    expected: set[str] = set()
    for n in (17, 3, 40, 1, 25, 9, 33, 12, 7, 28, 5, 19, 2, 36, 11):
        engine.compaction_state.summarised_turn_ids.add(f"turn-{n:03d}-anchor")
        expected.add(f"turn-{n:03d}-anchor")
    llm.queue_response(text="answer")

    async def go() -> None:
        user = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
        async for _ in engine.run(user):
            pass

    asyncio.run(go())
    return engine, expected


def _listed(events) -> list[list[str]]:
    return [list(e.payload["snapshot"]["compaction"]["summarised_turn_ids"])
            for e in events if e.name == "state_snapshot"]


def test_the_state_snapshot_event_lists_the_ids_as_the_pin_s_set_does() -> None:
    """The ``state_snapshot`` the turn persists, read from the engine's
    stream and handed to a stream of the host, lists the ids as the pin's
    snapshot lists its set; its dump says the same."""
    for stream in (InMemoryEventStream(), _RecordingStream()):
        engine, expected = _turn_with_ids(stream)
        events = stream.handed if isinstance(stream, _RecordingStream) else stream.stream_for("t", "r")
        listed = _listed(events)
        assert listed, "the turn persisted no snapshot"
        assert all(ids == list(expected) for ids in listed), listed
        dumped = [e.model_dump(mode="json") for e in events if e.name == "state_snapshot"]
        assert all(d["payload"]["snapshot"]["compaction"]["summarised_turn_ids"] == list(expected)
                   for d in dumped)
