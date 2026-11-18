# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``engine.snapshot()`` hands out its own dicts and lists every time.

The dump of each message is kept as Python objects beside the engine and a
snapshot is a copy of it (``rt/snapshot_py.rs``). Nothing of that may show:
a snapshot is plain JSON, equal to the one taken before, shares no dict and
no list with it or with what is kept, and survives anything done to an
earlier one. A history that grew, was rebuilt, cut or changed in the middle
gives the snapshot of that history.
"""
from __future__ import annotations

import copy
import gc
import json

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolResultBlock, ToolUseBlock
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


def _message(i: int) -> Message:
    if i % 5 == 3:
        return Message(
            role=MessageRole.assistant,
            content_blocks=[
                TextBlock(text=f"calling {i} \u00e9\u4e2d"),
                ToolUseBlock(tool_call_id=f"c{i}", name="Read", arguments_json='{"path": "a"}'),
            ],
        )
    if i % 5 == 4:
        return Message(
            role=MessageRole.tool,
            content_blocks=[
                ToolResultBlock(tool_call_id=f"c{i - 1}", content="x" * 50, metadata={"k": [i, {"deep": [None, True]}]}),
            ],
        )
    return Message(
        role=MessageRole.user if i % 2 == 0 else MessageRole.assistant,
        content_blocks=[TextBlock(text=f"m{i} " + "y" * 40)],
        metadata={"k": i, "big": 2**63 + i, "ratio": i / 7, "nested": {"a": [1, 2, 3], "empty": {}, "none": None}},
    )


def _filled(n: int) -> QueryEngine:
    engine = _engine()
    for i in range(n):
        engine.history.append(_message(i))
    return engine


def _containers(value, path="$"):
    """Every dict and list of a JSON value, with where it is."""
    if isinstance(value, dict):
        yield path, value
        for key, item in value.items():
            yield from _containers(item, f"{path}.{key}")
    elif isinstance(value, list):
        yield path, value
        for index, item in enumerate(value):
            yield from _containers(item, f"{path}[{index}]")


def _wreck(snapshot: dict) -> None:
    """Change every dict and list of a snapshot in place."""
    for _, container in list(_containers(snapshot)):
        if isinstance(container, dict):
            container["wrecked"] = object()
            for key in [k for k in container if k != "wrecked"][:2]:
                del container[key]
        else:
            container.append("wrecked")
            container.reverse()


def test_a_snapshot_is_plain_json_and_equal_to_the_one_before() -> None:
    engine = _filled(70)
    first = engine.snapshot()
    second = engine.snapshot()
    assert first == second
    assert json.loads(json.dumps(first)) == first
    assert len(first["history"]) == 70
    # The dump of a message is what the message dumps to.
    for index, message in enumerate(engine.history):
        assert first["history"][index] == message.model_dump(mode="json")
    # The key the history stands at is where it was built.
    assert list(first) == list(json.loads(json.dumps(first)))


def test_no_dict_or_list_is_shared_between_two_snapshots() -> None:
    engine = _filled(40)
    snapshots = [engine.snapshot() for _ in range(3)]
    seen: dict[int, str] = {}
    for number, snapshot in enumerate(snapshots):
        for path, container in _containers(snapshot):
            assert id(container) not in seen, f"snapshot {number} {path} is {seen.get(id(container))}"
            seen[id(container)] = f"snapshot {number} {path}"
    # And none of a snapshot's containers twice inside it.
    assert len(seen) == sum(1 for snapshot in snapshots for _ in _containers(snapshot))


def test_what_is_done_to_a_snapshot_does_not_show_in_the_next() -> None:
    engine = _filled(40)
    pristine = copy.deepcopy(engine.snapshot())
    for _ in range(3):
        taken = engine.snapshot()
        assert taken == pristine
        _wreck(taken)
        assert taken != pristine
    assert engine.snapshot() == pristine
    # The engine's own history did not see it either.
    assert [m.model_dump(mode="json") for m in engine.history] == pristine["history"]


def test_a_history_that_changed_gives_the_snapshot_of_that_history() -> None:
    engine = _filled(40)
    before = engine.snapshot()
    # Grown.
    engine.history.append(_message(40))
    grown = engine.snapshot()
    assert grown["history"][:40] == before["history"]
    assert grown["history"][40] == _message(40).model_dump(mode="json") | {"created_at": grown["history"][40]["created_at"]}
    # Cut.
    kept = list(engine.history)[:10]
    engine.history = kept
    cut = engine.snapshot()
    assert cut["history"] == before["history"][:10]
    # A message replaced in the middle, the others the same objects.
    changed = list(engine.history)
    changed[4] = Message(role=MessageRole.user, content_blocks=[TextBlock(text="replaced")])
    engine.history = changed
    replaced = engine.snapshot()
    assert replaced["history"][4]["content_blocks"][0]["text"] == "replaced"
    assert replaced["history"][:4] == before["history"][:4]
    assert replaced["history"][5:] == before["history"][5:10]
    assert replaced["history"] == [m.model_dump(mode="json") for m in engine.history]
    # Emptied, and filled again.
    engine.history = []
    assert engine.snapshot()["history"] == []
    engine.history.append(_message(1))
    assert engine.snapshot()["history"] == [m.model_dump(mode="json") for m in engine.history]


def test_a_fresh_engine_with_the_same_messages_gives_the_same_snapshot() -> None:
    # What is kept is the engine's: another engine over the same message
    # objects dumps them itself and comes to the same.
    engine = _filled(25)
    warm = engine.snapshot()
    other = _engine()
    other.history = list(engine.history)
    assert other.snapshot()["history"] == warm["history"]
    assert engine.snapshot() == warm


def _tracked() -> int:
    gc.collect()
    return len(gc.get_objects())


def test_what_is_kept_for_the_next_snapshot_is_not_tracked_by_the_collector() -> None:
    # The kept dumps are five containers a message; tracked, they would
    # lengthen every full collection of the host by the size of the history.
    engine = _filled(500)
    baseline = _tracked()
    engine.snapshot()
    grew = _tracked() - baseline
    assert grew < 50, f"a snapshot of 500 messages left {grew} objects tracked"
    # Kept for a message appended since, too.
    engine.history.append(_message(500))
    baseline = _tracked()
    engine.snapshot()
    assert _tracked() - baseline < 20


def test_a_snapshot_handed_out_is_tracked_where_it_can_hold_a_cycle() -> None:
    engine = _filled(30)
    engine.snapshot()
    taken = engine.snapshot()  # a copy of what is kept
    for path, container in _containers(taken):
        holds_container = isinstance(container, list) or any(
            isinstance(v, (dict, list)) for v in container.values())
        if holds_container:
            assert gc.is_tracked(container), path
    # A cycle made through a copy is collected.
    message = taken["history"][0]
    message["self"] = message
    probe = []
    message["probe"] = probe
    import weakref

    class Marker:
        pass

    marker = Marker()
    probe.append(marker)
    ref = weakref.ref(marker)
    del taken, message, probe, marker
    gc.collect()
    assert ref() is None
    # An atomic dict put into a copied dict later makes the copy tracked.
    fresh = engine.snapshot()
    block = fresh["history"][0]["content_blocks"][0]
    block["more"] = {"x": [1]}
    assert gc.is_tracked(block)
