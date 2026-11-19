# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A cycle through a native object's lock is freed, not only finalized.

A weak reference cannot tell: CPython clears the weak references of what it
finds unreachable *before* it runs the finalizers and then counts the
references again (``handle_resurrected_objects``), and an object that count
finds referenced from outside goes back into the old generation alive. A
traversal that visits one reference fewer than the collector counts there
keeps the whole cycle - with its weak references already cleared - for
ever. So these tests count the live instances of the host's class among the
objects the collector tracks (``gc.get_objects()``) after one collection.

Cycles through a lock the collection reads (an engine's ports, a registry's
tools, a bus's handlers), a hundred of each, with the wheel's hook in
``gc.callbacks`` and without it: none may be left.
"""
from __future__ import annotations

import asyncio
import gc
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from typing import Any

import pytest

import test_engine_surface_gc_cycles as cycles
from conftest import _native

#: The collecting thread's pause between two collections, in seconds.
COLLECTOR_PAUSE = 0.001
#: How long a turn waits for the collecting thread's next collection, in seconds.
COLLECTION_WAIT = 30.0

ROUNDS = 100


async def _a_collection_lands(collections: list[int]) -> None:
    """Wait, inside a running turn, until the collecting thread has collected
    once more: every turn then meets a collection while its state is live,
    however fast the turns or slow the collections on this host."""
    start = collections[0]
    deadline = time.monotonic() + COLLECTION_WAIT
    while collections[0] == start:
        assert time.monotonic() < deadline, "no collection landed inside the turn"
        await asyncio.sleep(COLLECTOR_PAUSE)


def _alive(cls: type) -> int:
    return sum(1 for o in gc.get_objects() if type(o) is cls)


class _Handler:
    """A bus handler that refers back to the bus."""

    def __init__(self, bus: Any) -> None:
        self.bus = bus

    async def __call__(self, payload: Any) -> None:  # noqa: ARG002
        return None


class _RegistryTool(cycles._Tool):
    """A tool of a plain native registry that refers back to it."""


def _engine_provider() -> None:
    cycles._provider_holds_it()


def _engine_tool() -> None:
    cycles._tool_holds_it()


def _engine_dispatcher() -> None:
    cycles._dispatcher_holds_it()


def _engine_all() -> None:
    cycles._all_of_them()


def _registry_tool() -> None:
    from protocore.runtime.tool_registry import ToolRegistry

    registry = ToolRegistry()
    tool = _RegistryTool()
    registry.register(tool)
    tool.registry = registry


def _bus_handler() -> None:
    from protocore.events import EventBus

    bus = EventBus()
    bus.subscribe("e", _Handler(bus))


#: Each case: what makes one cycle, and the host class to count.
CASES: dict[str, tuple[Callable[[], None], type]] = {
    "engine-provider": (_engine_provider, cycles._Provider),
    "engine-tool": (_engine_tool, cycles._Tool),
    "engine-dispatcher": (_engine_dispatcher, cycles._Dispatcher),
    "engine-all": (_engine_all, cycles._Dispatcher),
    "registry-tool": (_registry_tool, _RegistryTool),
    "bus-handler": (_bus_handler, _Handler),
}


@contextmanager
def _hook(installed: bool) -> Iterator[None]:
    saved = list(gc.callbacks)
    if not installed:
        gc.callbacks[:] = [c for c in saved if getattr(c, "__name__", "") != "_gc_phase"]
    try:
        assert _native.runtime_info()["gc_hook_installed"] is installed
        yield
    finally:
        gc.callbacks[:] = saved


@pytest.mark.parametrize("hook", ["hook", "no-hook"])
@pytest.mark.parametrize("case", sorted(CASES))
def test_a_hundred_cycles_through_a_lock_are_freed_by_one_collection(case: str, hook: str) -> None:
    make, cls = CASES[case]
    gc.collect()
    before = _alive(cls)
    with _hook(hook == "hook"):
        gc.disable()
        try:
            for _ in range(ROUNDS):
                make()
            assert _alive(cls) - before == ROUNDS, "a cycle went before the collection"
        finally:
            gc.enable()
        gc.collect()
        left = _alive(cls) - before
    # Not above the count before: cycles an earlier collection left (a
    # wheel that resurrected them) may go with this one too.
    assert left <= 0, f"{left} of {ROUNDS} cycles survived the collection (resurrected, never freed)"


def test_the_cycles_are_freed_while_turns_run_on_workers_and_another_thread_collects() -> None:
    """Turns of engines in a cycle run on the runtime's workers while another
    thread collects all the time: every host object stays whole while its
    turn runs, and once the turns are over one collection frees every cycle."""
    from protocore.contracts.types import Message, MessageRole, TextBlock

    force = getattr(_native, "_inline_max_history", None)
    if force is not None:
        force(0)
    stop = threading.Event()
    collections = [0]

    def collect() -> None:
        # A millisecond between collections: the loop's thread gets the GIL
        # between two of them, while a collection still lands in every step
        # of a turn (a full one takes longer than the pause on any heap).
        while not stop.is_set():
            gc.collect()
            collections[0] += 1
            stop.wait(COLLECTOR_PAUSE)

    gc.collect()
    before = _alive(cycles._Provider)
    collector = threading.Thread(target=collect)
    collector.start()
    try:
        async def go() -> None:
            for round_ in range(60):
                registry = cycles.InMemoryToolRegistry()
                tool = cycles._Tool()
                registry.register(tool)
                provider = cycles._Provider(calls=1)
                provider.note = {"round": [round_]}
                engine = cycles._engine(provider, registry)
                provider.engine = engine
                tool.engine = engine
                user = Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])
                events = []
                async for event in engine.run(user):
                    if not events:
                        await _a_collection_lands(collections)
                    events.append(event)
                assert events
                assert provider.seen == 2
                assert provider.note == {"round": [round_]}
                assert tool.engine is engine
                del engine, provider, tool, registry, events
                await asyncio.sleep(0)

        asyncio.run(go())
    finally:
        stop.set()
        collector.join()
        if force is not None:
            force(None)
    # Every turn met at least one collection while it ran.
    assert collections[0] >= 60, f"{collections[0]} collections over 60 turns"
    gc.collect()
    left = _alive(cycles._Provider) - before
    assert left == 0, f"{left} of 60 engine cycles survived (resurrected, never freed)"
