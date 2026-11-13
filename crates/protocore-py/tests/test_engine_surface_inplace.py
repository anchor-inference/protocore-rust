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

# The turn's own reads happen on the thread that polls it: the consumer's
# step on the loop's thread, or a worker of the runtime, whose look asks the
# loop to make it. Every test here holds on both.
pytestmark = pytest.mark.turn_paths("consumer", "runtime")


def _engine(llm: InMemoryLLMProvider | None = None, rc: LoopConstants | None = None) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=rc or LoopConstants(model_context_window=1_000_000),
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


async def test_after_the_turn_the_engine_holds_what_the_consumer_changed_during_it() -> None:
    """A message changed between two events of the turn, read after it."""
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


async def test_the_request_the_turn_sends_reads_a_change_made_during_the_turn() -> None:
    """What the turn itself reads while it works, not what is read after it:
    a change the consumer makes between two events is in the next request."""
    llm = InMemoryLLMProvider()
    engine = _engine(llm)
    first = _user("one", k="before")
    engine.history.append(first)
    llm.queue_tool_call_response(tool_call_id="t1", tool_name="Missing", tool_input={})
    llm.queue_response(text="the answer")
    sent = 0
    async for event in engine.run(_user("go")):
        if len(llm.calls) == 1 and sent == 0:
            # The first request is out; the turn has not sent the second.
            sent = 1
            first.metadata["k"] = "after"
    assert sent == 1 and len(llm.calls) == 2
    assert llm.calls[0].messages[0].metadata == {"k": "before"}
    assert llm.calls[1].messages[0].metadata == {"k": "after"}


async def test_a_change_made_in_answer_to_an_eviction_is_in_the_request() -> None:
    """The request's history holds the history's own messages: what the
    consumer changes in answer to ``TOOL_RESULT_EVICTED``, which comes after
    the request's history is made, is what the request sends."""
    from protocore.runtime.events.types import EventType

    llm = InMemoryLLMProvider()
    engine = _engine(llm, LoopConstants(model_context_window=1_000_000, result_eviction_enabled=True))
    first = _user("read it", k=1)
    engine.history.extend([
        first,
        Message(role=MessageRole.assistant,
                content_blocks=[ToolUseBlock(tool_call_id="old", name="Read", arguments_json="{}")]),
        Message(role=MessageRole.tool,
                content_blocks=[ToolResultBlock(tool_call_id="old", content="file body " * 20)]),
    ])
    llm.queue_response(text="done")
    kinds = []
    async for event in engine.run(_user("go")):
        kinds.append(event.type)
        if event.type is EventType.TOOL_RESULT_EVICTED:
            engine.history[0].metadata["k"] = 2
    assert EventType.TOOL_RESULT_EVICTED in kinds
    sent = llm.calls[-1].messages
    assert sent[0].metadata == {"k": 2}
    # The evicted result is the view's own copy, as on the pin.
    assert any(isinstance(b, ToolResultBlock) and b.metadata.get("evicted") for m in sent for b in m.content_blocks)


# --- a message that no longer reads as one ---------------------------------

def _unbuilt() -> type[BaseException]:
    from protocore._rs import UnbuiltError

    return UnbuiltError


async def _drain(engine: QueryEngine, message: Message) -> list:
    return [event async for event in engine.run(message)]


# A message's metadata and a block's take any object, as on construction:
# the crate's value gets what of it is data. Its reasoning items do not, so
# a value that is not data there leaves the whole message unreadable.


def _reasoned() -> list[Message]:
    """`_finished()`, the call's message carrying reasoning items."""
    call, result = _finished()
    call = Message(
        role=call.role, content_blocks=call.content_blocks, metadata=dict(call.metadata),
        reasoning_items=[{"type": "reasoning", "id": "r1"}],
    )
    return [call, result]


async def test_a_message_that_stops_reading_as_one_refuses_the_run() -> None:
    """A correct change and a value that is not data in the same message:
    the history cannot hold the message as it stands, and the run says so
    rather than reading the message as it was."""
    llm = InMemoryLLMProvider()
    engine = _engine(llm)
    engine.history.extend(_reasoned())
    llm.queue_response(text="the answer")
    call = engine.history[0]
    for message in engine.history:
        message.metadata.pop(SESSION_HISTORY_SEED_METADATA_KEY)
    call.reasoning_items[0]["handle"] = object()
    with pytest.raises(_unbuilt(), match="no longer reads as a message"):
        await _drain(engine, _user("go"))
    # And so does every later call that reads the history, until the value
    # is taken out again: then the change made beside it is what is read.
    with pytest.raises(_unbuilt()):
        _history_has_terminal_tool_result(engine)
    del call.reasoning_items[0]["handle"]
    assert SESSION_HISTORY_SEED_METADATA_KEY not in _dumped(engine)[0]["metadata"]
    await _drain(engine, _user("go"))
    assert run_has_final_answer(engine) is True


def test_a_read_after_the_look_that_failed_raises() -> None:
    engine = _engine()
    engine.history.extend(_reasoned())
    message = engine.history[0]
    message.metadata.pop(SESSION_HISTORY_SEED_METADATA_KEY)
    message.reasoning_items[0]["when"] = object()
    # The read that meets it first cannot raise from inside the native
    # read; the next call into the engine does, and every one after it.
    _history_has_terminal_tool_result(engine)
    with pytest.raises(_unbuilt()):
        _dumped(engine)
    with pytest.raises(_unbuilt()):
        _dumped(engine)
    message.reasoning_items[0]["when"] = [1, 2]
    dumped = _dumped(engine)[0]
    assert SESSION_HISTORY_SEED_METADATA_KEY not in dumped["metadata"]
    assert dumped["reasoning_items"][0]["when"] == [1, 2]


async def test_a_message_that_stops_reading_as_one_during_the_turn_ends_it() -> None:
    llm = InMemoryLLMProvider()
    engine = _engine(llm)
    engine.history.extend(_reasoned())
    items = engine.history[0].reasoning_items  # handed out before the turn
    llm.queue_tool_call_response(tool_call_id="t1", tool_name="Missing", tool_input={})
    llm.queue_response(text="the answer")
    seen = []
    with pytest.raises(_unbuilt(), match="no longer reads as a message"):
        async for event in engine.run(_user("go")):
            seen.append(event)
            if len(seen) == 1:
                items[0]["handle"] = object()
    # The turn did not read on past the message it could not read: the
    # second request never went out.
    assert len(llm.calls) <= 1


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
