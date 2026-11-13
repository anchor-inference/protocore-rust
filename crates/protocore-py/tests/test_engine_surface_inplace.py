# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A message of ``engine.history`` changed in place is what the engine holds.

On the pin the history is a list of the Python objects, so
``engine.history[i].metadata.pop(k)`` is what the turn, a predicate or a
snapshot reads next. Here they read the crate's messages
(``engine/history.rs``): the message that handed Python a container is looked
at again before native code reads the engine, and the value it stands for now
takes its place. The Python object stays the object of that place.
"""
from __future__ import annotations

import gc

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import (
    SESSION_HISTORY_SEED_METADATA_KEY,
    TERMINAL_TOOL_METADATA_KEY,
    Message,
    MessageRole,
    TextBlock,
    ToolResultBlock,
    ToolUseBlock,
)
from protocore.runtime.query import _history_has_terminal_tool_result, run_has_final_answer
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

from conftest import collect


def _engine(llm: InMemoryLLMProvider | None = None, **config: object) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=1_000_000), **config,
        ),
        llm_provider=llm or InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _user(text: str, **metadata: object) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)], metadata=dict(metadata))


def _finished(call_id: str = "c1") -> list[Message]:
    """A terminal call and its successful result, marked as a prior run's."""
    seed = {SESSION_HISTORY_SEED_METADATA_KEY: True}
    return [
        Message(
            role=MessageRole.assistant,
            content_blocks=[ToolUseBlock(tool_call_id=call_id, name="Finalize", arguments_json="{}")],
            metadata=dict(seed),
        ),
        Message(
            role=MessageRole.tool,
            content_blocks=[
                ToolResultBlock(tool_call_id=call_id, content="done", metadata={TERMINAL_TOOL_METADATA_KEY: True})
            ],
            metadata=dict(seed),
        ),
    ]


def _dumped(engine: QueryEngine) -> list[dict]:
    return engine.snapshot()["history"]


def test_a_metadata_key_popped_in_place_is_gone_for_the_snapshot_and_the_predicates() -> None:
    engine = _engine()
    engine.history.extend(_finished())
    # A prior run's terminal result does not count for this run...
    assert _history_has_terminal_tool_result(engine) is False
    assert all(SESSION_HISTORY_SEED_METADATA_KEY in m["metadata"] for m in _dumped(engine))
    # ...until the mark is taken off the messages where they are.
    for message in engine.history:
        message.metadata.pop(SESSION_HISTORY_SEED_METADATA_KEY, None)
    assert _history_has_terminal_tool_result(engine) is True
    assert all(SESSION_HISTORY_SEED_METADATA_KEY not in m["metadata"] for m in _dumped(engine))
    # Put back through an alias kept from before: seen too.
    kept = [m.metadata for m in engine.history]
    for metadata in kept:
        metadata[SESSION_HISTORY_SEED_METADATA_KEY] = True
    assert _history_has_terminal_tool_result(engine) is False
    assert all(m["metadata"][SESSION_HISTORY_SEED_METADATA_KEY] is True for m in _dumped(engine))


def test_the_object_of_a_changed_message_stays_the_object_of_its_place() -> None:
    engine = _engine()
    first, second = _user("one"), _user("two", k=1)
    engine.history.extend([first, second])
    second.metadata["k"] = 2
    second.metadata["new"] = {"deep": [1]}
    assert _dumped(engine)[1]["metadata"] == {"k": 2, "new": {"deep": [1]}}
    assert engine.history[0] is first and engine.history[1] is second
    assert list(engine.history) == [first, second]
    # A value changed deeper down, with the same keys.
    second.metadata["new"]["deep"].append(2)
    assert _dumped(engine)[1]["metadata"]["new"] == {"deep": [1, 2]}
    assert engine.history[1] is second
    # Changed and changed back: the history holds what it held.
    second.metadata["k"] = 3
    second.metadata["k"] = 2
    assert _dumped(engine)[1]["metadata"]["k"] == 2
    # The message is still the one a later write of the history keeps.
    engine.history.append(_user("three"))
    assert engine.history[1] is second
    second.metadata.clear()
    assert _dumped(engine)[1]["metadata"] == {}
    assert len(engine.history) == 3


def test_a_tool_result_block_changed_in_place_is_seen() -> None:
    engine = _engine()
    engine.history.extend(_finished())
    for message in engine.history:
        message.metadata.pop(SESSION_HISTORY_SEED_METADATA_KEY, None)
    assert _history_has_terminal_tool_result(engine) is True
    result = engine.history[1].content_blocks[0]
    result.metadata[TERMINAL_TOOL_METADATA_KEY] = False
    assert _history_has_terminal_tool_result(engine) is False
    assert _dumped(engine)[1]["content_blocks"][0]["metadata"][TERMINAL_TOOL_METADATA_KEY] is False
    result.metadata[TERMINAL_TOOL_METADATA_KEY] = True
    assert _history_has_terminal_tool_result(engine) is True


def test_a_message_read_before_it_is_put_in_is_watched_from_then_on() -> None:
    # Opened first, then appended, set by index and extended with.
    engine = _engine()
    opened = [_user(f"m{i}", k=i) for i in range(4)]
    kept = [m.metadata for m in opened]  # every one has handed its metadata out
    engine.history.append(opened[0])
    engine.history.extend([opened[1], _user("plain")])
    engine.history[2] = opened[2]
    engine.history = list(engine.history) + [opened[3]]
    for metadata in kept:
        metadata["k"] = "changed"
    assert [m["metadata"]["k"] for m in _dumped(engine)] == ["changed"] * 4
    assert list(engine.history) == opened


def test_one_message_object_in_two_engines_is_seen_by_both() -> None:
    a, b = _engine(), _engine()
    shared = _user("shared", k=1)
    a.history.append(shared)
    b.history.extend([_user("b's own"), shared])
    assert _dumped(a)[0]["metadata"] == {"k": 1} and _dumped(b)[1]["metadata"] == {"k": 1}
    shared.metadata["k"] = 2
    # The engine asked second still sees it, and the one asked first again.
    assert _dumped(b)[1]["metadata"] == {"k": 2}
    assert _dumped(a)[0]["metadata"] == {"k": 2}
    shared.metadata["k"] = 3
    assert _dumped(a)[0]["metadata"] == {"k": 3}
    assert _dumped(b)[1]["metadata"] == {"k": 3}
    assert a.history[0] is shared and b.history[1] is shared
    # An engine that lets the message go stops looking; the other goes on.
    a.history.clear()
    shared.metadata["k"] = 4
    assert _dumped(a) == []
    assert _dumped(b)[1]["metadata"] == {"k": 4}


def test_a_message_the_engine_made_is_watched_once_python_reads_it() -> None:
    # A message the history was given by another list of the same objects,
    # read only later, through the engine.
    engine = _engine()
    engine.history = [_user(f"m{i}") for i in range(50)]
    assert _dumped(engine)[7]["metadata"] == {}
    engine.history[7].metadata["late"] = True
    assert _dumped(engine)[7]["metadata"] == {"late": True}
    for message in engine.history[40:]:
        message.metadata["tail"] = 1
    dumped = _dumped(engine)
    assert all(m["metadata"] == {"tail": 1} for m in dumped[40:])
    assert all(m["metadata"] == {} for i, m in enumerate(dumped[:40]) if i != 7)


def test_a_history_far_behind_the_log_of_hand_outs_still_finds_its_messages() -> None:
    # More messages hand something out elsewhere than the log keeps.
    engine = _engine()
    mine = _user("mine", k=1)
    engine.history.append(_user("other"))
    engine.history.append(mine)
    crowd = _engine()
    crowd.history = [_user(f"c{i}") for i in range(9000)]
    for message in crowd.history:
        message.metadata  # noqa: B018 - the read hands the dict out
    engine.history[0].metadata["found"] = True
    assert _dumped(engine)[0]["metadata"] == {"found": True}
    del crowd
    gc.collect()
    mine.metadata["k"] = 2
    assert _dumped(engine)[1]["metadata"] == {"k": 2}


async def test_a_turn_reads_what_a_hook_changed_in_place() -> None:
    """The turn's own reads: a message changed between two of its steps."""
    from protocore.tests_support.adapters import InMemoryLLMProvider as Llm

    llm = Llm()
    engine = _engine(llm)
    engine.history.extend(_finished())
    seeded = list(engine.history)
    llm.queue_response(text="the answer")
    seen = []
    async for event in engine.run(_user("go")):
        seen.append(event)
        if len(seen) == 1:
            # The consumer's own code, between two events of the turn.
            for message in seeded:
                message.metadata.pop(SESSION_HISTORY_SEED_METADATA_KEY, None)
    assert _history_has_terminal_tool_result(engine) is True
    dumped = _dumped(engine)
    assert all(SESSION_HISTORY_SEED_METADATA_KEY not in m["metadata"] for m in dumped[:2])
    assert engine.history[0] is seeded[0] and engine.history[1] is seeded[1]
    assert run_has_final_answer(engine) is True


# --- which messages are looked at -----------------------------------------

def _watched(engine: QueryEngine) -> int:
    watched = getattr(engine.history, "_watched", None)
    if watched is None:
        pytest.skip("needs a wheel built with rt-testing")
    return watched()


def _touch(engine: QueryEngine) -> None:
    """A native read of the history: the look at what changed comes first."""
    run_has_final_answer(engine)


def test_a_call_that_reads_no_history_looks_at_no_message() -> None:
    engine = _engine()
    engine.history = [_user(f"m{i}", k=i) for i in range(5)]
    for message in engine.history:
        message.metadata  # noqa: B018
    # Reads of the engine that are not reads of its history.
    assert engine.state is not None and engine.turn_count == 0 and engine.is_terminal is False
    assert _watched(engine) == 0  # nothing looked yet: the hand-outs are still in the log
    _touch(engine)
    assert _watched(engine) == 5


def test_only_a_message_that_handed_out_what_can_change_is_watched() -> None:
    engine = _engine()
    engine.history = [_user(f"m{i}", k=i) for i in range(30)]
    engine.history.extend(_finished())
    _touch(engine)
    assert _watched(engine) == 0
    # Text, an enumeration member, a moment, blocks of text: nothing of
    # that changes in place.
    for message in engine.history[:30]:
        assert message.role is MessageRole.user
        assert message.content_blocks[0].text.startswith("m")
        assert message.created_at is not None
    _touch(engine)
    assert _watched(engine) == 0
    # A dictionary does, and so does a block that carries one.
    engine.history[3].metadata  # noqa: B018
    engine.history[31].content_blocks  # noqa: B018
    _touch(engine)
    assert _watched(engine) == 2
    # Let go of by the history: not watched any more.
    del engine.history[1:]
    _touch(engine)
    assert _watched(engine) == 0
    engine.history[0].metadata["late"] = 1
    _touch(engine)
    assert _watched(engine) == 1
    assert _dumped(engine)[0]["metadata"] == {"k": 0, "late": 1}


def test_live_controls_read_the_mode_and_the_thinking_off_the_same_config() -> None:
    # A host that switches its config in place to a thinking deep run: the
    # check reads both fields where the host put them, as the reference reads
    # self.config, and the run mode alone does not refuse.
    engine = _engine()
    assert engine.config.thinking_enabled is False
    object.__setattr__(engine.config, "thinking_enabled", True)
    object.__setattr__(engine.config, "run_mode", "deep")
    engine.apply_live_controls(model_name="other")
    assert engine._live_thinking_enabled is None
    # Thinking switched back off in place: the deep run refuses again.
    object.__setattr__(engine.config, "thinking_enabled", False)
    with pytest.raises(ValueError, match="deep_requires_thinking"):
        engine.apply_live_controls(model_name="another")
