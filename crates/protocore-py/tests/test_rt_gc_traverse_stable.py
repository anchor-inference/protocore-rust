# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A collection sees a native object hold the same references in every pass.

CPython traverses a container twice in one collection: once to subtract the
references it holds from its children's counts, once to rescue the children of
what is reachable. A native object whose traversal reads state a worker of the
runtime changes without the GIL - a lock the worker takes, the count of an
``Arc`` it clones - must answer both passes alike. When the first pass visits a
child and the second does not, the child is left in the garbage although the
object still holds it: the collector clears the weak references to it and runs
its finalizer (``__del__``) while a store or a port still lends it out. (The
check CPython makes after the finalizers finds the reference from outside and
keeps the object - finalized, its weak references gone.)

``_GcRaceProbe`` holds a host object behind such state and changes the state
from a thread of its own all the time. The object stays reachable throughout
and must come out of every collection with its weak references and without
its finalizer having run.
"""
from __future__ import annotations

import asyncio
import gc
import threading
import time
import weakref

import pytest

from conftest import _native

Probe = getattr(_native, "_GcRaceProbe", None)

pytestmark = pytest.mark.skipif(Probe is None, reason="needs the rt-testing feature")

COLLECTIONS = 300
#: The collecting thread's pause between two collections, in seconds.
COLLECTOR_PAUSE = 0.001
#: How long a turn waits for the collecting thread's next collection, in seconds.
COLLECTION_WAIT = 30.0


async def _a_collection_lands(collections: list[int]) -> None:
    """Wait, inside a running turn, until the collecting thread has collected
    once more: every turn then meets a collection while its state is live,
    however fast the turns or slow the collections on this host."""
    start = collections[0]
    deadline = time.monotonic() + COLLECTION_WAIT
    while collections[0] == start:
        assert time.monotonic() < deadline, "no collection landed inside the turn"
        await asyncio.sleep(COLLECTOR_PAUSE)


class Record:
    """A host object with a finalizer, counted when it runs."""

    finalized: list = []

    def __init__(self) -> None:
        self.payload = [1, 2, 3]

    def __del__(self) -> None:
        Record.finalized.append(id(self))


def _ballast() -> list:
    # Enough tracked objects that the two passes over the probe are apart.
    return [[i] for i in range(50_000)]


@pytest.mark.parametrize("mode", ["lock", "arc"])
def test_a_host_object_behind_state_a_thread_changes_survives_collections(mode: str) -> None:
    ballast = _ballast()
    Record.finalized.clear()
    record = Record()
    alive = weakref.ref(record)
    probe = Probe(record, mode)
    del record
    try:
        for i in range(COLLECTIONS):
            gc.collect()
            assert alive() is not None, f"collection {i} cleared the weak reference while the probe held it"
            assert Record.finalized == [], f"collection {i} finalized it while the probe held it"
            held = probe.get()
            assert held is alive()
            assert held.payload == [1, 2, 3]
            del held
    finally:
        probe.stop()
    del ballast


def test_turns_on_workers_and_a_collecting_thread_leave_the_host_objects_whole() -> None:
    """Native turns run on the runtime's workers (every turn is the runtime's)
    while another thread collects all the time: the host's provider, tool and
    the records it handed the outcome store stay whole."""
    from protocore.contracts.tools import Tool
    from protocore.contracts.types import Message, MessageRole, TextBlock, ToolDefinition, ToolParameterSchema
    from protocore.contracts.types import ToolResult
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    class Echo(Tool):
        def __init__(self) -> None:
            self.marks = {"calls": [0]}

        @property
        def name(self) -> str:
            return "echo"

        @property
        def definition(self) -> ToolDefinition:
            return ToolDefinition(name="echo", description="Echo.",
                                  parameters=ToolParameterSchema(properties={"text": {"type": "string"}}))

        async def invoke(self, context, arguments):  # noqa: ANN001 - the port's signature
            self.marks["calls"][0] += 1
            return ToolResult(tool_call_id="", content=str(arguments.get("text", "")), is_error=False)

    force = getattr(_native, "_inline_max_history", None)
    if force is not None:
        force(0)
    stop = threading.Event()
    collections = [0]

    def collect() -> None:
        # A millisecond between collections: the loop's thread gets the GIL
        # between two of them (without the pause a full collection on a large
        # heap held it for most of each second on 3.14).
        while not stop.is_set():
            gc.collect()
            collections[0] += 1
            stop.wait(COLLECTOR_PAUSE)

    collector = threading.Thread(target=collect)
    collector.start()
    try:
        async def go() -> None:
            for round_ in range(40):
                tool = Echo()
                tool_alive = weakref.ref(tool)
                llm = InMemoryLLMProvider()
                llm.note = {"round": [round_]}
                registry = InMemoryToolRegistry()
                registry.register(tool)
                engine = QueryEngine(
                    config=QueryEngineConfig(run_id=f"r{round_}", tenant_id="t", session_id="s", model_name="m"),
                    llm_provider=llm,
                    tool_registry=registry,
                    event_stream=InMemoryEventStream(),
                    hook_manager=InMemoryHookManager(),
                    skill_store=InMemorySkillStore(),
                    blob_store=InMemoryBlobStore(),
                )
                llm.queue_tool_call_response(tool_call_id="c1", tool_name="echo", tool_input={"text": "ping"})
                llm.queue_response(text="done")
                user = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
                landed = False
                async for _ in engine.run(user):
                    if not landed:
                        await _a_collection_lands(collections)
                        landed = True
                assert tool_alive() is tool
                assert tool.marks == {"calls": [1]}
                assert llm.note == {"round": [round_]}

        asyncio.run(go())
    finally:
        stop.set()
        collector.join()
        if force is not None:
            force(None)
    # Every turn met at least one collection while it ran.
    assert collections[0] >= 40, f"{collections[0]} collections over 40 turns"


reuse_answer = getattr(_native, "_gc_arc_reuse_answer", None)


@pytest.mark.skipif(reuse_answer is None, reason="needs the rt-testing feature")
def test_an_arc_made_where_a_finalizer_freed_one_is_answered_for_itself() -> None:
    """A finalizer the collector runs drops an ``Arc`` the collection already
    answered (followed: its holder alone held it) and makes others until one
    takes the freed address; that one is shared. It must not inherit the
    freed one's answer: a shared ``Arc`` is not followed."""
    answers: list = []

    class Finalizes:
        def __init__(self) -> None:
            self.cycle = self

        def __del__(self) -> None:
            answers.append(reuse_answer())

    Finalizes()
    gc.collect()
    assert answers, "the finalizer did not run in the collection"
    assert answers[0] is not None, "the finalizer ran outside a collection the hook opened"
    reused, followed = answers[0]
    assert followed is False, f"a shared Arc was followed (its address reused: {reused})"


HoldProbe = getattr(_native, "_GcLockHoldProbe", None)


@pytest.mark.skipif(HoldProbe is None, reason="needs the rt-testing feature")
def test_a_lock_taken_after_the_first_pass_and_held_past_any_wait_keeps_its_object() -> None:
    """The lock is free when the collection first reads it, then a thread
    takes it and keeps it for longer than a traversal would wait: the later
    passes still see the object the first one saw."""
    ballast = _ballast()
    Record.finalized.clear()
    record = Record()
    alive = weakref.ref(record)
    probe = HoldProbe(record, 1500)
    del record
    probe.arm()
    gc.collect()
    assert alive() is not None, "the collection cleared the weak reference while the probe held it"
    assert Record.finalized == [], "the collection finalized it while the probe held it"
    held = probe.get()
    assert held is alive()
    assert held.payload == [1, 2, 3]
    del held, ballast




def test_the_runtime_says_whether_the_collection_hook_is_in_place() -> None:
    """``gc.callbacks`` holds the wheel's hook from import on; a host that
    resets the list is told by ``runtime_info()``."""
    info = getattr(_native, "runtime_info")
    assert info()["gc_hook_installed"] is True
    saved = list(gc.callbacks)
    try:
        gc.callbacks.clear()
        assert info()["gc_hook_installed"] is False
    finally:
        gc.callbacks[:] = saved
    assert info()["gc_hook_installed"] is True
