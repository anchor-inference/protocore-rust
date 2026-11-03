# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Cancellation, closing and the consumer's task, as the reference's async
generator has them (``query_engine.py:1991-2151``)."""
from __future__ import annotations

import asyncio
import contextvars
import gc
import inspect

import pytest

from conftest import collect
from protocore.native import run_generator

CV = contextvars.ContextVar("cv", default=None)


async def _start_and_cancel(gen_body, delay=0.05, msg=None):
    task = asyncio.create_task(gen_body())
    await asyncio.sleep(delay)
    task.cancel(msg)
    return task


async def test_the_entry_is_a_real_async_generator(scripted):
    gen = run_generator(None, scripted([("emit", 1)]))
    assert inspect.isasyncgen(gen)
    assert [e async for e in gen] == [1]


async def test_cancel_on_a_native_await_emits_nothing_more_and_raises_the_same_error(scripted):
    log = []

    async def snapshot():
        await asyncio.sleep(0.01)
        log.append("snapshot")

    turn = scripted(
        [("emit", 1), ("sleep", 30), ("emit", 2)],
        finally_steps=[("host", 0, (), False), ("emit", "from-finally")],
        hosts=[snapshot],
    )
    events, caught = [], []

    async def consume():
        try:
            async for ev in run_generator(None, turn):
                events.append(ev)
        except asyncio.CancelledError as exc:
            caught.append(exc)
            raise

    task = await _start_and_cancel(consume, msg="stop it")
    with pytest.raises(asyncio.CancelledError) as outside:
        await task
    assert events == [1]
    assert log == ["snapshot"]
    assert turn.outcomes == ["cancelled"]
    # The object the task was cancelled with (it carries the message), not a
    # fresh CancelledError of the bridge.
    assert caught[0].args == ("stop it",)
    assert outside.value is caught[0]


async def test_an_inline_coroutine_is_cancelled_on_its_own_await_before_the_next_step(scripted):
    log = []

    async def tool():
        try:
            await asyncio.sleep(30)
        finally:
            log.append("tool-finally")

    async def teardown():
        log.append("turn-finally")

    turn = scripted(
        [("host", 0, (), False), ("state_push", 1)],
        finally_steps=[("host", 1, (), False)],
        hosts=[tool, teardown],
    )
    task = await _start_and_cancel(lambda: collect(turn))
    with pytest.raises(asyncio.CancelledError):
        await task
    assert log == ["tool-finally", "turn-finally"]
    assert turn.state.values() == []


async def test_a_cancellation_the_host_swallows_lets_the_turn_go_on(scripted):
    async def tool():
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            return "swallowed"
        return "slept"

    turn = scripted([("host", 0, (), True), ("emit", "after")], hosts=[tool])
    task = await _start_and_cancel(lambda: collect(turn))
    assert await task == ["swallowed", "after"]
    assert turn.outcomes == ["ok"]


async def test_inline_code_runs_in_the_consumers_task_and_context(scripted):
    seen = {}

    async def hook():
        seen["task"] = asyncio.current_task()
        CV.set("from-hook")
        return CV.get()

    def sync_hook():
        seen["sync_task"] = asyncio.current_task()
        return "sync"

    turn = scripted(
        [("host", 0, (), True), ("host_sync", 1, (), True), ("emit", "end")],
        hosts=[hook, sync_hook],
    )
    gen = run_generator(None, turn)
    assert await gen.__anext__() == "from-hook"
    # Written by the hook, visible to the consumer after __anext__.
    assert CV.get() == "from-hook"
    assert await gen.__anext__() == "sync"
    assert await gen.__anext__() == "end"
    await gen.aclose()
    assert seen["task"] is asyncio.current_task()
    assert seen["sync_task"] is asyncio.current_task()


async def test_a_host_task_copies_the_context_and_is_cancelled_and_awaited(scripted):
    log = []

    async def worker():
        CV.set("in-task")
        log.append(asyncio.current_task())
        try:
            await asyncio.sleep(30)
        finally:
            log.append("task-finally")

    async def teardown():
        log.append("turn-finally")

    turn = scripted([("task", 0, (), False)], finally_steps=[("host", 1, (), False)], hosts=[worker, teardown])
    consumer = asyncio.create_task(collect(turn))
    await asyncio.sleep(0.05)
    assert log[0] is not consumer
    consumer.cancel()
    with pytest.raises(asyncio.CancelledError):
        await consumer
    assert log[1:] == ["task-finally", "turn-finally"]
    assert CV.get() is None


async def test_a_second_cancel_during_the_closing_snapshot_skips_what_follows(scripted):
    log = []

    async def snapshot():
        try:
            await asyncio.sleep(0.2)
            log.append("snapshot-done")
        finally:
            log.append("snapshot-exit")

    async def retire():
        log.append("retire")

    def make():
        return scripted(
            [("sleep", 30)],
            finally_steps=[("host", 0, (), False), ("host", 1, (), False)],
            hosts=[snapshot, retire],
        )

    # One cancel: the body is interrupted, the snapshot and what follows run.
    turn = make()
    task = await _start_and_cancel(lambda: collect(turn))
    with pytest.raises(asyncio.CancelledError):
        await task
    assert log == ["snapshot-done", "snapshot-exit", "retire"]

    # A second cancel while the snapshot runs: the snapshot is interrupted and
    # nothing after it runs.
    log.clear()
    turn = make()
    task = await _start_and_cancel(lambda: collect(turn))
    await asyncio.sleep(0.05)
    task.cancel("second")
    with pytest.raises(asyncio.CancelledError) as second:
        await task
    assert log == ["snapshot-exit"]
    assert second.value.args == ("second",)
    assert isinstance(second.value.__context__, asyncio.CancelledError)


async def test_aclose_runs_the_finally_part_and_refuses_its_events(scripted):
    log = []

    async def snapshot():
        log.append("snapshot")

    turn = scripted(
        [("emit", 1), ("emit", 2)],
        finally_steps=[("host", 0, (), False), ("emit", "late")],
        hosts=[snapshot],
    )
    gen = run_generator(None, turn)
    assert await gen.__anext__() == 1
    await gen.aclose()
    assert log == ["snapshot"]
    assert turn.outcomes == ["closed"]


async def test_a_dropped_generator_is_closed_by_the_loop(scripted):
    log = []

    async def snapshot():
        log.append("snapshot")

    turn = scripted([("emit", 1), ("emit", 2)], finally_steps=[("host", 0, (), False)], hosts=[snapshot])
    gen = run_generator(None, turn)
    assert await gen.__anext__() == 1
    del gen
    gc.collect()
    for _ in range(50):
        if log:
            break
        await asyncio.sleep(0.01)
    assert log == ["snapshot"]


async def test_no_prefetch_the_turn_waits_at_its_emit(scripted):
    turn = scripted([("emit", 1), ("state_push", 7), ("emit", 2)])
    gen = run_generator(None, turn)
    assert await gen.__anext__() == 1
    await asyncio.sleep(0.1)
    assert turn.state.values() == []
    assert await gen.__anext__() == 2
    assert turn.state.values() == [7]
    await gen.aclose()


async def test_cancel_in_the_consumers_body_leaves_the_turn_at_its_emit(scripted):
    log = []

    async def snapshot():
        log.append("snapshot")

    turn = scripted([("emit", 1), ("state_push", 1), ("emit", 2)], finally_steps=[("host", 0, (), False)], hosts=[snapshot])

    async def consume():
        async for _ in run_generator(None, turn):
            await asyncio.sleep(30)

    task = await _start_and_cancel(consume)
    with pytest.raises(asyncio.CancelledError):
        await task
    assert turn.state.values() == []
    # `async for` left by an exception does not close the generator; the
    # loop's asyncgen hooks do once it is collected, as in the reference.
    del task
    gc.collect()
    for _ in range(50):
        if log:
            break
        await asyncio.sleep(0.01)
    assert log == ["snapshot"]
    assert turn.outcomes == ["closed"]


async def test_a_turn_that_never_started_closes_without_running(scripted):
    turn = scripted([("state_push", 1)])
    gen = run_generator(None, turn)
    await gen.aclose()
    assert turn.outcomes == []
    assert turn.state.values() == []
