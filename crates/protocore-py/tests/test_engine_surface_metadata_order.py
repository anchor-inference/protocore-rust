# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The order of the keys of a message's ``metadata`` is data, and a host changes it in place.

A dump of the pin's message lists the keys in the order the dictionary holds
them. The same keys moved in place (``d["a"] = d.pop("a")``, ``d.clear()`` and
``d.update(...)``) are the same data in another order, and the engine has to
see that as a change: the snapshot, a dump of the message and the request
list the keys as the host's dictionary does.
"""
from __future__ import annotations

import gc
import json

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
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

COUNT = 12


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


def _opened() -> QueryEngine:
    engine = _engine()
    engine.history = [
        Message(role=MessageRole.user if i % 2 == 0 else MessageRole.assistant,
                content_blocks=[TextBlock(text=f"m{i}")],
                metadata={"a": i, "b": "x", "c": [1, 2], "nested": {"p": 1, "q": 2, "r": 3}})
        for i in range(COUNT)
    ]
    gc.collect()
    return engine


def _round(engine: QueryEngine) -> None:
    """The host's wrapper: read ``metadata`` of every message, keep nothing; then a native read."""
    for message in engine.history:
        message.metadata.get("private")
    run_has_final_answer(engine)


def _reorders() -> dict:
    def move_one(metadata: dict) -> None:
        metadata["a"] = metadata.pop("a")

    def clear_and_update(metadata: dict) -> None:
        items = list(metadata.items())
        metadata.clear()
        metadata.update(reversed(items))

    def nested_move(metadata: dict) -> None:
        metadata["nested"]["p"] = metadata["nested"].pop("p")

    def nested_clear_and_update(metadata: dict) -> None:
        nested = metadata["nested"]
        items = list(nested.items())
        nested.clear()
        nested.update(reversed(items))

    def insert_before(metadata: dict) -> None:
        metadata.update({"z": 0})
        metadata["b"] = metadata.pop("b")

    return {"move one": move_one, "clear and update": clear_and_update, "nested move": nested_move,
            "nested clear and update": nested_clear_and_update, "insert and move": insert_before}


def _orders(metadata: dict) -> list:
    return [list(metadata), list(metadata["nested"])]


@pytest.mark.parametrize("rounds", [0, 1, 3])
@pytest.mark.parametrize("name", list(_reorders()))
def test_a_key_moved_in_place_in_a_history_reaches_the_snapshot_in_the_host_order(name: str, rounds: int) -> None:
    engine = _opened()
    for _ in range(rounds):
        _round(engine)
    target = engine.history[3]
    _reorders()[name](target.metadata)
    wanted = _orders(target.metadata)
    dumped = engine.snapshot()["history"]
    assert _orders(dumped[3]["metadata"]) == wanted
    assert json.dumps(dumped[3]["metadata"]) == json.dumps(target.metadata)
    # The others are as they were, in their order.
    assert _orders(dumped[2]["metadata"]) == [["a", "b", "c", "nested"], ["p", "q", "r"]]
    # And the next rounds: the order stays what the host left.
    for _ in range(3):
        _round(engine)
    assert _orders(engine.snapshot()["history"][3]["metadata"]) == wanted
    assert _orders(engine.history[3].model_dump()["metadata"]) == wanted


@pytest.mark.parametrize("name", list(_reorders()))
def test_a_key_moved_in_place_shows_in_a_dump_of_the_message(name: str) -> None:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="t")],
                      metadata={"a": 1, "b": "x", "c": [1, 2], "nested": {"p": 1, "q": 2, "r": 3}})
    message.metadata["a"]  # read once: the dictionary is the message's
    _reorders()[name](message.metadata)
    wanted = _orders(message.metadata)
    assert _orders(message.model_dump()["metadata"]) == wanted
    assert _orders(message.model_dump(mode="json")["metadata"]) == wanted
    assert _orders(json.loads(message.model_dump_json())["metadata"]) == wanted
    assert _orders(message.model_copy().metadata) == wanted


def test_the_same_keys_in_the_same_order_are_not_a_change() -> None:
    engine = _opened()
    for _ in range(3):
        _round(engine)
    engine.history[4].metadata["a"] = engine.history[4].metadata["a"]
    engine.history[5].metadata.update({"b": "x"})
    dumped = engine.snapshot()["history"]
    assert _orders(dumped[4]["metadata"]) == [["a", "b", "c", "nested"], ["p", "q", "r"]]
    assert _orders(dumped[5]["metadata"]) == [["a", "b", "c", "nested"], ["p", "q", "r"]]
