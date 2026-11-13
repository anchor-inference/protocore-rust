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
