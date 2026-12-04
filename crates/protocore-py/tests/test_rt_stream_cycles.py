# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A cycle through a native turn stream is collected, as the pin collects the
same cycle through its async generator.

A turn stream keeps the task that first stepped it (weakly, as the pin's
generator, which does not refer to its task at all) and that task's event
loop; a task whose result is the stream it stepped is then no cycle, and one
whose context refers back to it is a cycle the collector frees.
"""
from __future__ import annotations

import asyncio
import contextvars
import gc
import json
import os
import subprocess
import sys
import weakref
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_rt_stream_abandon_probe.py")


def _engine():
    from protocore.contracts.types import Message, MessageRole, TextBlock
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    llm = InMemoryLLMProvider()
    llm.queue_response(text="hello there")
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m"),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]))
    return engine


def _opener(generator):
    """The native opener the wheel's async generator iterates the stream of."""
    cells = dict(zip(generator.__code__.co_freevars, generator.__closure__ or ()))
    return cells["opener"].cell_contents


def _cycle(finish: bool) -> weakref.ref:
    """A task whose result is the native stream it stepped (``Task ->
    TurnStream -> Task``), the stream run to its end (``finish``) or left
    after its first event; the loop closed, nothing outside holding either."""
    from protocore.runtime import query

    loop = asyncio.new_event_loop()
    try:
        async def step():
            stream = _opener(query._query_raw)(_engine())
            await stream.next()
            if finish:
                while True:
                    try:
                        await stream.next()
                    except StopAsyncIteration:
                        break
            return stream

        task = loop.create_task(step())
        loop.run_until_complete(task)
        assert task.result().task is task
        gone = weakref.ref(task)
        del task
    finally:
        loop.close()
    return gone


def test_a_task_holding_the_stream_it_stepped_is_collected_once_the_turn_ended() -> None:
    gone = _cycle(finish=True)
    gc.collect()
    assert gone() is None


def test_a_task_holding_the_stream_it_left_mid_turn_is_collected() -> None:
    """The turn still waits for its consumer to take the first event: the
    runtime polls it, but keeps no strong hold of the consumer's task."""
    gone = _cycle(finish=False)
    gc.collect()
    assert gone() is None


class _Scope:
    """A request scope a context var holds, which keeps its task (as
    structlog, anyio scopes and request-local frameworks do)."""

    def __init__(self, task: asyncio.Task) -> None:
        self.task = task


_SCOPE: contextvars.ContextVar = contextvars.ContextVar("scope")


@pytest.mark.parametrize("finish", [False, True], ids=["left-mid-turn", "run-to-end"])
@pytest.mark.parametrize("loop_open", [False, True], ids=["loop-closed", "loop-running"])
def test_a_context_var_that_refers_to_the_task_does_not_keep_the_cycle(finish: bool, loop_open: bool) -> None:
    """The consumer's task sets a context var to a value that refers back to
    the task before it steps the stream: the drive keeps the task's context,
    and through it the task, yet the cycle is freed by one collection."""
    from protocore.runtime import query

    gc.collect()
    before = sum(1 for o in gc.get_objects() if type(o) is _Scope)
    loop = asyncio.new_event_loop()
    try:
        async def step():
            _SCOPE.set(_Scope(asyncio.current_task()))
            stream = _opener(query._query_raw)(_engine())
            await stream.next()
            if finish:
                while True:
                    try:
                        await stream.next()
                    except StopAsyncIteration:
                        break
            asyncio.current_task().kept = stream

        refs = []
        for _ in range(20):
            task = loop.create_task(step())
            loop.run_until_complete(task)
            refs.append(weakref.ref(task))
            del task
        if loop_open:
            # What the loop still holds of the last task (its callbacks) goes
            # with its next iterations. The loop's own reader of the native
            # turns' wake-ups keeps no consumer's context.
            for _ in range(3):
                loop.run_until_complete(asyncio.sleep(0))
        else:
            loop.close()
        gc.collect()
        left = sum(1 for o in gc.get_objects() if type(o) is _Scope) - before
        alive = sum(ref() is not None for ref in refs)
    finally:
        if not loop.is_closed():
            loop.close()
    assert (left, alive) == (0, 0), f"{left} scopes and {alive} tasks of 20 survived the collection"


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _abandoned(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env,
                         timeout=300)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


def test_a_turn_left_mid_way_in_a_cycle_ends_as_the_pins_once_collected() -> None:
    """The task, the engine and its provider are freed, the engine is left in
    the pin's state and no lifecycle coordinate fires that the pin does not
    fire - with the loop closed and with it still running."""
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    pin, wheel = _abandoned(str(tree)), _abandoned()
    assert pin["loop_closed"]["task_freed"] and pin["loop_running"]["engine_freed"], pin
    assert wheel == pin


def _rss_anon_kib() -> int:
    for line in Path("/proc/self/status").read_text().splitlines():
        if line.startswith("RssAnon:"):
            return int(line.split()[1])
    raise AssertionError("no RssAnon in /proc/self/status")


@pytest.mark.skipif(not Path("/proc/self/status").exists(), reason="reads RssAnon of Linux /proc")
def test_a_thousand_turns_left_mid_way_leave_nothing_behind() -> None:
    """Turns left after their first event, each in a cycle through its task,
    on one running loop: once collected, none is held (every task is freed)
    and the anonymous memory of the process does not grow with their number."""
    from protocore.runtime import query

    loop = asyncio.new_event_loop()

    async def step():
        stream = _opener(query._query_raw)(_engine())
        await stream.next()
        asyncio.current_task().kept = stream

    def leave(count: int) -> list:
        refs = []
        for _ in range(count):
            task = loop.create_task(step())
            loop.run_until_complete(task)
            refs.append(weakref.ref(task))
            del task
        for _ in range(3):
            loop.run_until_complete(asyncio.sleep(0))
            gc.collect()
        return refs

    try:
        leave(200)
        before = _rss_anon_kib()
        refs = leave(1000)
        after = _rss_anon_kib()
    finally:
        loop.close()
    assert sum(ref() is not None for ref in refs) == 0
    assert after - before < 4096, f"RssAnon grew by {after - before} KiB over 1000 turns left mid-way"
