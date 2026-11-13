# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Work a turn leaves running: the branches of a fail-fast gather once one
of them failed, the task ``asyncio.shield`` wraps.

In the reference these are tasks of the loop: they go on beside the turn
and after it, they call the host for as long as the loop runs, the
cancellation of the consumer is not theirs, and the loop cancels them when
it shuts down (``query.py:4343-4507``, ``query_engine.py:2149-2151``).
"""
from __future__ import annotations

import asyncio
import contextvars
import threading

import pytest

from conftest import collect, wait_until
from protocore.native import run_generator

CV = contextvars.ContextVar("left_running", default="unset")


async def _until(predicate, timeout=5.0):
    """Let the loop run until ``predicate`` holds."""
    deadline = asyncio.get_running_loop().time() + timeout
    while not predicate() and asyncio.get_running_loop().time() < deadline:
        await asyncio.sleep(0.005)
    return predicate()


async def test_a_branch_left_running_calls_the_host_after_the_turn_ended(scripted):
    log = []
    gate = asyncio.Event()

    async def slow(tag):
        await gate.wait()
        log.append(("async", tag, asyncio.current_task() is not None))
        return tag

    def sync(tag):
        log.append(("sync", tag, threading.current_thread() is threading.main_thread()))

    async def task(tag):
        await asyncio.sleep(0)
        log.append(("task", tag))

    turn = scripted(
        [
            (
                "fail_fast",
                [
                    [("host", 0, ("first",)), ("host_sync", 1, ("second",)), ("host", 0, ("third",)), ("task", 2, ("fourth",))],
                    [("loop_sleep", 0.01), ("raise", "one call failed")],
                ],
            ),
        ],
        hosts=[slow, sync, task],
    )
    # The failure is the turn's at once: the branch still running is not
    # waited for.
    with pytest.raises(RuntimeError, match="one call failed"):
        await collect(turn)
    assert log == []
    assert turn.outcomes == ["raise"]
    # Nobody consumes the turn any more; the branch goes on, and every kind
    # of call it makes is answered.
    gate.set()
    assert await _until(lambda: len(turn.outcomes) == 2), (turn.outcomes, log)
    assert log == [("async", "first", True), ("sync", "second", True), ("async", "third", True), ("task", "fourth")]
    assert turn.outcomes == ["raise", "left:ok"]


async def test_a_branch_left_running_goes_on_beside_the_turn(scripted):
    log = []

    async def step(tag):
        await asyncio.sleep(0.01)
        log.append(tag)

    turn = scripted(
        [
            (
                "fail_fast",
                [
                    [("host", 0, ("left-1",)), ("host", 0, ("left-2",))],
                    [("raise", "failed")],
                ],
            ),
        ],
        # The turn's `finally` part outlasts the branch: both are served.
        finally_steps=[("host", 0, ("finally-1",)), ("loop_sleep", 0.05), ("host", 0, ("finally-2",))],
        hosts=[step],
    )
    with pytest.raises(RuntimeError, match="failed"):
        await collect(turn)
    assert sorted(log) == ["finally-1", "finally-2", "left-1", "left-2"]
    assert log.index("left-2") < log.index("finally-2")
    assert turn.outcomes == ["left:ok", "raise"]


async def test_the_consumers_cancellation_is_not_for_a_branch_left_running(scripted):
    log = []
    release = asyncio.Event()

    async def held(tag):
        try:
            await release.wait()
        except asyncio.CancelledError:
            log.append(("cancelled", tag))
            raise
        log.append(("done", tag))

    turn = scripted(
        [
            (
                "fail_fast",
                [
                    # A cancellable await on the drive's own signal, then a
                    # call into the host.
                    [("sleep", 0.05), ("host", 0, ("left",))],
                    [("raise", "failed")],
                ],
            ),
        ],
        finally_steps=[("sleep", 30)],
        hosts=[held],
    )

    async def consume():
        await collect(turn)

    consumer = asyncio.create_task(consume())
    await asyncio.sleep(0.02)
    consumer.cancel()
    with pytest.raises(asyncio.CancelledError):
        await consumer
    # The turn took the cancellation, on its own await.
    assert turn.outcomes == ["cancelled"]
    await asyncio.sleep(0.1)
    assert log == [], "the branch was cancelled with the consumer"
    release.set()
    assert await _until(lambda: len(turn.outcomes) == 2)
    assert log == [("done", "left")]
    assert turn.outcomes == ["cancelled", "left:ok"]


async def test_a_shielded_call_runs_to_its_end_when_the_consumer_is_cancelled(scripted):
    log = []
    release = asyncio.Event()

    async def retire(tag):
        log.append(("started", tag, asyncio.current_task().get_name()))
        try:
            await release.wait()
        except asyncio.CancelledError:
            log.append(("cancelled", tag))
            raise
        log.append(("done", tag))

    def after(tag):
        log.append(("sync", tag))

    turn = scripted(
        [("emit", 1), ("shield", [("host", 0, ("retire",)), ("host_sync", 1, ("after",))]), ("emit", 2)],
        hosts=[retire, after],
    )
    events = []

    async def consume():
        async for event in run_generator(None, turn):
            events.append(event)

    consumer = asyncio.create_task(consume(), name="the-consumer")
    assert await _until(lambda: log != [])
    # `asyncio.shield(ensure_future(...))`: the call is a task of its own,
    # not a step of the consumer's.
    assert log[0][:2] == ("started", "retire") and log[0][2] != "the-consumer"
    consumer.cancel()
    with pytest.raises(asyncio.CancelledError):
        await consumer
    assert events == [1]
    assert turn.outcomes == ["cancelled"]
    assert len(log) == 1, "the shielded call was cancelled"
    release.set()
    assert await _until(lambda: len(turn.outcomes) == 2)
    assert log[1:] == [("done", "retire"), ("sync", "after")]
    assert turn.outcomes == ["cancelled", "left:ok"]


async def test_a_shield_nobody_cancels_is_awaited_in_place(scripted):
    async def value():
        await asyncio.sleep(0.01)
        return "shielded"

    turn = scripted([("shield", [("host", 0, (), True)]), ("emit", "after")], hosts=[value])
    assert await collect(turn) == ["shielded", "after"]
    assert turn.outcomes == ["ok"]


async def test_work_handed_to_the_drive_runs_in_a_copy_of_the_consumers_context(scripted):
    seen = []

    async def read(tag):
        seen.append((tag, CV.get()))
        CV.set(f"written by {tag}")
        await asyncio.sleep(0)
        seen.append((tag, CV.get()))

    def read_sync(tag):
        seen.append((tag, CV.get()))
        CV.set(f"written by {tag}")

    CV.set("the consumer's")
    turn = scripted(
        [("detach", [("loop_sleep", 0.02), ("host", 0, ("async",)), ("host_sync", 1, ("sync",))]), ("emit", 1)],
        hosts=[read, read_sync],
    )
    assert await collect(turn) == [1]
    assert turn.outcomes == ["ok"]
    assert seen == []
    assert await _until(lambda: len(turn.outcomes) == 2)
    assert turn.outcomes == ["ok", "left:ok"]
    # The work is a task of its own: its calls share its context, a copy of
    # the consumer's, and what they write there stays there.
    assert seen == [("async", "the consumer's"), ("async", "written by async"), ("sync", "written by async")]
    assert CV.get() == "the consumer's"


async def test_an_event_of_work_left_running_has_nobody_to_go_to(scripted):
    turn = scripted([("detach", [("loop_sleep", 0.02), ("emit", "late")]), ("emit", 1)])
    assert await collect(turn) == [1]
    assert await _until(lambda: len(turn.outcomes) == 2)
    assert turn.outcomes == ["ok", "left:closed"]


async def test_a_host_error_reaches_the_work_left_running(scripted):
    async def broken():
        raise ValueError("no")

    turn = scripted([("detach", [("loop_sleep", 0.02), ("host", 0, ())]), ("emit", 1)], hosts=[broken])
    assert await collect(turn) == [1]
    assert await _until(lambda: len(turn.outcomes) == 2)
    assert turn.outcomes == ["ok", "left:port:builtins.ValueError"]


def test_the_loop_cancels_what_was_left_running_when_it_shuts_down(scripted):
    log = []

    async def hang(tag):
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            log.append(("cancelled", tag))
            raise

    turn = scripted(
        [("fail_fast", [[("host", 0, ("left",)), ("host", 0, ("never",))], [("loop_sleep", 0.01), ("raise", "failed")]])],
        hosts=[hang],
    )

    async def main():
        with pytest.raises(RuntimeError, match="failed"):
            await collect(turn)

    # `asyncio.run` cancels the tasks still pending and closes the loop.
    asyncio.run(main())
    assert log == [("cancelled", "left")]
    assert wait_until(lambda: len(turn.outcomes) == 2), turn.outcomes
    assert turn.outcomes == ["raise", "left:port:asyncio.exceptions.CancelledError"]


def test_work_left_running_does_not_hang_on_a_loop_that_went_away(scripted):
    calls = []

    def sync(tag):
        calls.append(tag)

    turn = scripted([("detach", [("sleep_shielded", 0.2), ("host_sync", 0, ("too late",))]), ("emit", 1)], hosts=[sync])

    async def main():
        assert await collect(turn) == [1]

    asyncio.run(main())
    assert wait_until(lambda: len(turn.outcomes) == 2, timeout=10), turn.outcomes
    assert calls == []
    assert turn.outcomes == ["ok", "left:port:protocore.native.HostLoopClosed"]


# ----------------------------------------------------------------------
# The engine's own turn: a batch of concurrent-safe calls
# ----------------------------------------------------------------------


class _Stop(BaseException):
    """Not an ``Exception``: the dispatch does not make a tool error of it."""


async def test_a_read_of_a_batch_goes_on_after_another_one_failed_the_turn():
    from protocore.contracts.hooks import HookActionKind, HookEvent, HookResult
    from protocore.contracts.llm import LLMStreamEvent
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.tools import Tool
    from protocore.contracts.types import (
        Message,
        MessageRole,
        TextBlock,
        ToolDefinition,
        ToolParameterSchema,
        ToolResult,
    )
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    gate = asyncio.Event()
    log = []
    stop = _Stop("the host stops the run")

    class Read(Tool):
        is_concurrent_safe = True
        is_destructive = False

        @property
        def name(self):
            return "Read"

        @property
        def definition(self):
            return ToolDefinition(
                name="Read",
                description="read a file",
                parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=[]),
            )

        async def invoke(self, context, arguments):
            path = arguments["path"]
            log.append(("started", path))
            if path == "fails":
                await asyncio.sleep(0.01)
                raise stop
            await gate.wait()
            log.append(("returned", path))
            return ToolResult(tool_call_id="", content=f"read {path}")

    class Hooks(InMemoryHookManager):
        async def invoke(self, event, payload, tenant_id):
            if event is HookEvent.post_tool_use:
                await asyncio.sleep(0)
                log.append(("post_tool_use", payload.get("tool_call_id")))
            return HookResult(action=HookActionKind.ALLOW)

    class LLM:
        async def stream_with_tools(self, request):
            yield LLMStreamEvent(name="message_start", payload={})
            for call_id, path in (("c-slow", "slow"), ("c-fails", "fails")):
                yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": call_id, "tool_name": "Read"})
                yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": call_id, "final_input": {"path": path}})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})

        def count_tokens(self, text, model=None):
            return max(1, len(text) // 4)

    registry = InMemoryToolRegistry()
    registry.register(Read())
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-batch",
            tenant_id="tenant-test",
            session_id="sess-batch",
            model_name="m",
            rc=LoopConstants(model_context_window=8_192),
        ),
        llm_provider=LLM(),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=Hooks(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="read both")])
    # `asyncio.gather(*calls)`: the first failure is the turn's, at once.
    with pytest.raises(_Stop) as caught:
        async for _ in engine.run(message):
            pass
    assert caught.value is stop
    assert ("started", "slow") in log and ("returned", "slow") not in log
    # The other call was neither cancelled nor dropped: it runs on, and the
    # dispatch behind it still reaches the host.
    gate.set()
    assert await _until(lambda: ("post_tool_use", "c-slow") in log), log
    assert log.index(("returned", "slow")) < log.index(("post_tool_use", "c-slow"))


# ----------------------------------------------------------------------
# The engine's own turn: a child run retiring its background work
# ----------------------------------------------------------------------


class _Pool:
    """A pool that holds no records and takes its time to stop a scope."""

    def __init__(self):
        self.release = asyncio.Event()
        self.log = []

    def mark_session_attached(self, session_id):
        pass

    async def ensure_session_attached(self, session_id):
        return True

    def list(self, session_id):
        return []

    def get(self, task_id):
        return None

    async def refresh(self, task_id):
        return None

    def drain_wakes(self, session_id):
        return []

    async def stop_session(self, scope, grace_seconds=0.0):
        self.log.append(("started", scope, grace_seconds, asyncio.current_task().get_name()))
        try:
            await self.release.wait()
        except asyncio.CancelledError:
            self.log.append(("cancelled", scope))
            raise
        self.log.append(("stopped", scope))
        return []


def _child_engine(pool):
    from protocore.contracts.llm import LLMStreamEvent
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    class LLM:
        async def stream_with_tools(self, request):
            yield LLMStreamEvent(name="message_start", payload={})
            yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
            yield LLMStreamEvent(name="content_block_delta", payload={"text": "child answer"})
            yield LLMStreamEvent(name="content_block_stop", payload={})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

        def count_tokens(self, text, model=None):
            return max(1, len(text) // 4)

    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-child",
            tenant_id="tenant-test",
            session_id="sess-test",
            model_name="m",
            rc=LoopConstants(model_context_window=8_192, child_run_retire_grace_seconds=0.5),
            root_run_id="run-parent",
            parent_run_id="run-parent",
            subagent_id="researcher",
            run_depth=1,
            work_session_id="run-child-work",
        ),
        llm_provider=LLM(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.background_pool = pool
    return engine


def _go():
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])


async def test_a_child_run_waits_for_its_scope_to_stop():
    from protocore.runtime.loop_state import LoopState

    pool = _Pool()
    engine = _child_engine(pool)

    async def consume():
        async for _ in engine.run(_go()):
            pass

    consumer = asyncio.create_task(consume(), name="the-consumer")
    assert await _until(lambda: pool.log != [])
    # `asyncio.shield(asyncio.ensure_future(...))`: a task of its own.
    assert pool.log == [("started", "run-child-work", 0.5, pool.log[0][3])]
    assert pool.log[0][3] != "the-consumer"
    await asyncio.sleep(0.05)
    assert not consumer.done(), "the run did not wait for the retirement"
    pool.release.set()
    await consumer
    assert engine.state is LoopState.COMPLETED
    assert pool.log[1:] == [("stopped", "run-child-work")]


async def test_a_cancelled_child_run_still_stops_its_scope():
    pool = _Pool()
    engine = _child_engine(pool)

    async def consume():
        async for _ in engine.run(_go()):
            pass

    consumer = asyncio.create_task(consume(), name="the-consumer")
    assert await _until(lambda: pool.log != [])
    consumer.cancel()
    with pytest.raises(asyncio.CancelledError):
        await consumer
    # The shield took the cancellation; the retirement was not cancelled
    # and goes on after the run is over.
    assert len(pool.log) == 1, pool.log
    pool.release.set()
    assert await _until(lambda: len(pool.log) == 2)
    assert pool.log[1] == ("stopped", "run-child-work")


async def test_a_pool_without_stop_session_is_not_asked():
    from protocore.runtime.loop_state import LoopState

    class Plain(_Pool):
        stop_session = None

    pool = Plain()
    engine = _child_engine(pool)
    async for _ in engine.run(_go()):
        pass
    assert engine.state is LoopState.COMPLETED
    assert pool.log == []
