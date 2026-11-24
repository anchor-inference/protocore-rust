# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A history whose messages the host stamped in place is compared by shape, not by value.

The history remembers, for each message it watches, the shape of the metadata
dictionary when it was last found equal to what the history holds: which
dictionaries and lists, and which leaf objects (``engine/history.rs``,
``Opened::print``). Assigning the history its own objects again asks each
message whether it still has that shape, and compares values only for a
message that does not.

What is tested is a count (``_metadata_compares``, kept by a test build): the
engine's answers do not differ between comparing by shape and comparing by
value, only the time they cost does, and a time is not a test. A wheel that
does not keep the count fails these tests with an ``AttributeError`` rather than
with a wrong value; the values themselves (a change seen, a value put back) are
held by ``test_engine_surface_hot_metadata.py`` and ``test_engine_surface_inplace.py``,
which pass on either side.
"""
from __future__ import annotations

import gc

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

COUNT = 60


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


def _stamped() -> QueryEngine:
    engine = _engine()
    engine.history = [
        Message(role=MessageRole.user if i % 2 == 0 else MessageRole.assistant,
                content_blocks=[TextBlock(text=f"m{i}")], metadata={"k": i, "nested": {"a": [1, 2, 3]}})
        for i in range(COUNT)
    ]
    for message in engine.history:
        message.metadata.setdefault("host.run_id", "run-1")
    gc.collect()
    run_has_final_answer(engine)  # the look puts the stamped values in
    return engine


def _compares(engine: QueryEngine) -> tuple[int, int]:
    if getattr(engine.history, "_watched", None) is None:
        pytest.skip("needs a wheel built with rt-testing")
    return engine.history._metadata_compares()


def _assign(engine: QueryEngine) -> None:
    engine.history = [*engine.history]


def test_a_stamped_history_assigned_again_is_not_compared_by_value() -> None:
    engine = _stamped()
    _assign(engine)  # the shapes are learned the first time a message is found equal
    by_print, by_value = _compares(engine)
    for _ in range(3):
        _assign(engine)
    now_print, now_value = _compares(engine)
    assert now_value == by_value
    assert now_print - by_print >= 3 * COUNT


def test_a_value_the_host_replaced_is_compared_and_seen() -> None:
    engine = _stamped()
    _assign(engine)
    _assign(engine)
    engine.history[3].metadata["k"] = 33          # another int, another object
    engine.history[4].metadata["nested"]["a"][0] = 7
    engine.history[5].metadata["host.run_id"] = "run-2"
    engine.history[6].metadata["added"] = None
    before = _compares(engine)[1]
    _assign(engine)
    assert _compares(engine)[1] > before
    dumped = engine.snapshot()["history"]
    assert dumped[3]["metadata"]["k"] == 33
    assert dumped[4]["metadata"]["nested"]["a"] == [7, 2, 3]
    assert dumped[5]["metadata"]["host.run_id"] == "run-2"
    assert dumped[6]["metadata"]["added"] is None
    assert dumped[7]["metadata"]["host.run_id"] == "run-1"


def test_a_value_put_back_as_it_was_is_equal_again() -> None:
    engine = _stamped()
    _assign(engine)
    message = engine.history[2]
    message.metadata["k"] = 99
    _assign(engine)
    assert engine.snapshot()["history"][2]["metadata"]["k"] == 99
    message.metadata["k"] = 2
    _assign(engine)
    assert engine.snapshot()["history"][2]["metadata"]["k"] == 2
    assert engine.snapshot()["history"][2]["metadata"]["host.run_id"] == "run-1"
