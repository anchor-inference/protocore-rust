# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The persisted-history marker names the host's message objects, whatever happened to them in place.

On the pin the marker is a tuple of ``weakref.ref`` to the objects handed
over. A message whose metadata the store stamped after the hand-over is
still that object, and so is one put back by assigning the history its own
objects again: the next hand-over is an append. A message replaced by
another object, even an equal one, is a rewrite.
"""
from __future__ import annotations

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.history_persist import persist_history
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
            rc=LoopConstants(model_context_window=65_536),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _msg(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


def test_a_message_stamped_after_the_hand_over_is_still_the_one_handed_over() -> None:
    engine = _engine()
    a, b = _msg("a"), _msg("b")
    engine.history = [a, b]
    engine.note_history_persisted(tuple(engine.history))
    a.metadata["stamp"] = 1
    b.metadata.setdefault("stamp", 2)
    marker = engine.persisted_history_marker
    assert [ref() for ref in marker] == [a, b]
    assert all(ref() is obj for ref, obj in zip(marker, (a, b), strict=True))
    # The history's own objects assigned back keep their identity in the marker.
    engine.history = [*engine.history, _msg("c")]
    assert [ref() is obj for ref, obj in zip(engine.persisted_history_marker, (a, b), strict=True)] == [True, True]


def test_the_round_after_a_stamped_one_is_an_append() -> None:
    engine = _engine()
    deltas = []

    def write(eng: QueryEngine, delta) -> None:  # type: ignore[no-untyped-def]
        deltas.append(delta)
        for message in delta.history if delta.rewritten else delta.appended:
            message.metadata.setdefault("host.run_id", "run-1")

    engine.persist_history_delta = write  # type: ignore[attr-defined]
    history: list[Message] = []
    for i in range(5):
        history = [*history, _msg(f"m{i}")]
        engine.history = history
        persist_history(engine)
    assert [d.rewritten for d in deltas] == [True, False, False, False, False]
    assert [len(d.appended) for d in deltas] == [0, 1, 1, 1, 1]


def test_the_marker_is_the_tuple_noted_and_none_once_forgotten() -> None:
    engine = _engine()
    a = _msg("a")
    engine.history = [a]
    engine.note_history_persisted([a, _msg("not in the history")])
    marker = engine.persisted_history_marker
    assert isinstance(marker, tuple) and len(marker) == 2
    assert marker is engine.persisted_history_marker
    assert marker[0]() is a and marker[1]() is None
    engine.forget_persisted_history()
    assert engine.persisted_history_marker is None


def test_an_equal_message_put_in_its_place_is_a_rewrite() -> None:
    engine = _engine()
    a = _msg("a")
    a.metadata["stamp"] = 1
    engine.history = [a]
    engine.note_history_persisted(tuple(engine.history))
    twin = a.model_copy()
    assert twin == a and twin is not a
    engine.history = [twin]
    (ref,) = engine.persisted_history_marker
    assert ref() is a and ref() is not engine.history[0]
    deltas = []
    engine.persist_history_delta = lambda eng, delta: deltas.append(delta)  # type: ignore[attr-defined]
    persist_history(engine)
    assert [d.rewritten for d in deltas] == [True]
