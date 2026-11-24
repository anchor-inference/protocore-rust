# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host that reads ``message.metadata`` of every message every round.

A wrapper of ``build_context`` that filters the history by a metadata key
reads ``metadata`` of each message on every round and keeps none of it. A
message nothing but itself holds takes back what it handed out after the first
look (``types::rest_message``); one read again after that is a message the host
reads every round, and it keeps what it handed out, sealed while nothing of
the host reaches it, rather than making the dictionary again after every look
(``engine/history.rs``, ``EngineHistory::rests``). What the host changes
later, nested containers included, still reaches the engine, and the snapshot
holds containers of its own.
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

COUNT = 40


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
                content_blocks=[TextBlock(text=f"m{i}")], metadata={"k": i, "nested": {"a": [1, 2, 3]}})
        for i in range(COUNT)
    ]
    gc.collect()
    return engine


def _count(engine: QueryEngine, name: str) -> int:
    probe = getattr(engine.history, name, None)
    if probe is None:
        pytest.skip("needs a wheel built with rt-testing")
    return probe()


def _round(engine: QueryEngine) -> int:
    """The host's wrapper: read ``metadata`` of every message, keep nothing; then a native read."""
    seen = sum(1 for message in engine.history if not message.metadata.get("private"))
    run_has_final_answer(engine)
    return seen


def _dumped(engine: QueryEngine) -> list[dict]:
    return engine.snapshot()["history"]


def test_a_message_read_every_round_is_kept_and_sealed_from_the_second_look() -> None:
    engine = _opened()
    assert _round(engine) == COUNT
    # The first look: nothing holds what was handed out, so it is taken back.
    assert _count(engine, "_watched") == 0
    assert _round(engine) == COUNT
    # Read again after being taken back: kept, and sealed while nothing reaches it.
    assert _count(engine, "_watched") == COUNT
    assert _count(engine, "_sealed") == COUNT
    for _ in range(3):
        assert _round(engine) == COUNT
        assert _count(engine, "_sealed") == COUNT


def test_a_change_the_host_makes_to_a_kept_message_reaches_the_engine() -> None:
    engine = _opened()
    for _ in range(3):
        _round(engine)
    assert _count(engine, "_sealed") == COUNT
    engine.history[3].metadata["stamp"] = "x"
    engine.history[5].metadata["nested"]["a"].append(4)
    engine.history[7].metadata["nested"]["b"] = {"c": [1]}
    del engine.history[9].metadata["k"]
    dumped = _dumped(engine)
    assert dumped[3]["metadata"]["stamp"] == "x"
    assert dumped[5]["metadata"]["nested"]["a"] == [1, 2, 3, 4]
    assert dumped[7]["metadata"]["nested"]["b"] == {"c": [1]}
    assert "k" not in dumped[9]["metadata"]
    assert dumped[0]["metadata"] == {"k": 0, "nested": {"a": [1, 2, 3]}}
    # And the next rounds, with the changes now part of what the history holds.
    for _ in range(3):
        assert _round(engine) == COUNT
    again = _dumped(engine)
    assert again[3]["metadata"]["stamp"] == "x"
    assert again[5]["metadata"]["nested"]["a"] == [1, 2, 3, 4]


def test_a_value_replaced_by_an_equal_one_or_by_another_is_told_apart() -> None:
    engine = _opened()
    for _ in range(3):
        _round(engine)
    engine.history[1].metadata["k"] = 1          # the same value
    engine.history[2].metadata["k"] = 2.0        # an equal float
    engine.history[4].metadata["k"] = True       # an int and a bool differ
    engine.history[6].metadata["k"] = 2**62      # a large number
    engine.history[8].metadata["nested"] = {"a": [1, 2, 3]}  # a new container, the same data
    engine.history[10].metadata["nested"]["a"][1] = 9
    dumped = _dumped(engine)
    assert dumped[1]["metadata"]["k"] == 1 and type(dumped[1]["metadata"]["k"]) is int
    assert type(dumped[2]["metadata"]["k"]) is float
    assert dumped[4]["metadata"]["k"] is True
    assert dumped[6]["metadata"]["k"] == 2**62
    assert dumped[8]["metadata"]["nested"] == {"a": [1, 2, 3]}
    assert dumped[10]["metadata"]["nested"]["a"] == [1, 9, 3]


def test_a_kept_message_held_through_an_alias_is_not_sealed_and_its_change_is_seen() -> None:
    engine = _opened()
    for _ in range(3):
        _round(engine)
    alias = engine.history[11].metadata["nested"]["a"]
    for _ in range(2):
        _round(engine)
    assert _count(engine, "_sealed") == COUNT - 1
    alias.append(99)
    assert _dumped(engine)[11]["metadata"]["nested"]["a"] == [1, 2, 3, 99]
    del alias


def test_the_snapshot_holds_containers_of_its_own() -> None:
    engine = _opened()
    for _ in range(3):
        _round(engine)
    first = _dumped(engine)
    second = _dumped(engine)
    for at in range(COUNT):
        assert first[at]["metadata"] is not second[at]["metadata"]
        assert first[at]["metadata"]["nested"] is not second[at]["metadata"]["nested"]
    first[0]["metadata"]["nested"]["a"].append(7)
    assert engine.history[0].metadata["nested"]["a"] == [1, 2, 3]
    assert _dumped(engine)[0]["metadata"]["nested"]["a"] == [1, 2, 3]


def test_a_message_no_longer_in_the_history_is_let_go_of() -> None:
    engine = _opened()
    for _ in range(3):
        _round(engine)
    assert _count(engine, "_sealed") == COUNT
    del engine.history[COUNT // 2:]
    gc.collect()
    assert _round(engine) == COUNT // 2
    assert _count(engine, "_watched") == COUNT // 2
    engine.history = []
    gc.collect()
    assert _round(engine) == 0
    assert _count(engine, "_watched") == 0


def test_a_message_two_engines_hold_is_seen_by_both() -> None:
    first, second = _opened(), _engine()
    shared = list(first.history)
    second.history = shared
    del shared
    for _ in range(3):
        _round(first)
        _round(second)
    first.history[4].metadata["both"] = True
    assert _dumped(first)[4]["metadata"]["both"] is True
    assert _dumped(second)[4]["metadata"]["both"] is True


def test_a_change_made_through_the_collector_waits_for_the_next_hand_out_of_the_history() -> None:
    """Measured, and a silent difference of the wheel (``docs/native.md``, 20).

    A message is sealed when nothing of the host reaches it. ``gc.get_objects()``
    does, without the engine being told; the change reaches the engine as soon
    as the history hands the messages out again.
    """
    engine = _opened()
    for _ in range(3):
        _round(engine)
    assert _count(engine, "_sealed") == COUNT
    found = [o for o in gc.get_objects() if type(o) is dict and o.get("k") == 7 and "nested" in o]
    assert len(found) == 1
    found[0]["nested"]["a"].append(99)
    found[0]["via_collector"] = True
    del found
    assert _count(engine, "_sealed") == COUNT
    # Not seen while the message is sealed ...
    assert "via_collector" not in _dumped(engine)[7]["metadata"]
    # ... and seen once the history hands the messages out.
    assert engine.history[7].metadata["via_collector"] is True
    dumped = _dumped(engine)
    assert dumped[7]["metadata"]["via_collector"] is True
    assert dumped[7]["metadata"]["nested"]["a"] == [1, 2, 3, 99]
