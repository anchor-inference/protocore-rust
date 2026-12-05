# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Calls into the host: values, exceptions, timeouts, clocks, coroutines."""
from __future__ import annotations

import asyncio
import time

import pytest

from conftest import collect, free_loop_ticks


class ToolError(Exception):
    pass


async def test_a_host_exception_comes_back_as_the_same_object(scripted):
    raised = []

    async def tool():
        exc = ToolError("boom")
        raised.append(exc)
        raise exc

    log = []

    async def teardown():
        log.append("finally")

    turn = scripted([("host", 0, (), False), ("emit", "never")], finally_steps=[("host", 1, (), False)], hosts=[tool, teardown])
    with pytest.raises(ToolError) as caught:
        await collect(turn)
    assert caught.value is raised[0]
    assert log == ["finally"]
    assert turn.outcomes == [f"port:{__name__}.ToolError"]


async def test_a_base_exception_of_the_host_passes_through(scripted):
    def tool():
        raise KeyboardInterrupt("ctrl-c")

    turn = scripted([("host_sync", 0, (), False)], hosts=[tool])
    with pytest.raises(KeyboardInterrupt):
        await collect(turn)
    assert turn.outcomes == ["port:builtins.KeyboardInterrupt"]


async def test_a_native_error_and_a_panic_are_raised(scripted):
    with pytest.raises(RuntimeError, match="scripted failure"):
        await collect(scripted([("raise", "scripted failure")]))
    with pytest.raises(BaseException, match="native panic") as caught:
        await collect(scripted([("panic", "native panic")]))
    assert type(caught.value).__name__ == "PanicException"


async def test_values_cross_unchanged(scripted):
    marker = object()

    async def tool(a, b):
        return (a, b, marker)

    turn = scripted([("host", 0, (1, "x"), True), ("host_sync", 1, (), True)], hosts=[tool, lambda: [marker]])
    first, second = await collect(turn)
    assert first == (1, "x", marker) and first[2] is marker
    assert second[0] is marker


async def test_timeout_cancels_and_waits_and_keeps_a_swallowed_value(scripted):
    log = []

    async def slow():
        try:
            await asyncio.sleep(30)
        finally:
            log.append("slow-finally")

    async def stubborn():
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            await asyncio.sleep(0.01)
            return "late value"

    async def quick():
        return "quick"

    turn = scripted(
        [("timeout", 0.05, 0, ()), ("emit", "next"), ("timeout", 0.05, 1, ()), ("timeout", 1.0, 2, ())],
        hosts=[slow, stubborn, quick],
    )
    gen_events = []
    from protocore.native import run_generator

    async for ev in run_generator(None, turn):
        gen_events.append((ev, list(log)))
    assert gen_events == [
        ("timeout", ["slow-finally"]),
        ("next", ["slow-finally"]),
        ("late value", ["slow-finally"]),
        ("quick", ["slow-finally"]),
    ]


async def test_a_native_coroutine_returns_its_value_and_runs_inline_in_the_awaiting_task(scripted):
    seen = []

    async def hook():
        seen.append(asyncio.current_task())

    turn = scripted([("host", 0, (), False), ("return", {"answer": 42})], hosts=[hook])
    assert await turn.awaitable() == {"answer": 42}
    assert seen == [asyncio.current_task()]
    assert await scripted([("state_push", 1)]).awaitable() is None
    with pytest.raises(RuntimeError, match="scripted"):
        await scripted([("raise", "scripted")]).awaitable()


async def test_a_native_coroutine_is_awaited_once(scripted):
    aw = scripted([("return", 1)]).awaitable()
    assert await aw == 1
    with pytest.raises(RuntimeError):
        await aw


async def test_the_python_clocks_are_read_through_the_trampoline(scripted, monkeypatch):
    monkeypatch.setattr(time, "monotonic", lambda: 12345.5)
    assert await collect(scripted([("monotonic",)])) == [12345.5]


async def test_the_loop_timer_sleeps_on_the_loop(scripted):
    loop = asyncio.get_running_loop()
    start = loop.time()
    await collect(scripted([("loop_sleep", 0.05)]))
    assert loop.time() - start >= 0.05


async def test_a_loop_timer_sleep_is_cancellable(scripted):
    task = asyncio.create_task(collect(scripted([("loop_sleep", 30)])))
    await asyncio.sleep(0.05)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task


async def test_a_loop_timer_deadline_is_armed_while_an_inline_host_call_hangs(scripted):
    cancelled = []

    async def hangs():
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            cancelled.append(True)
            raise

    loop = asyncio.get_running_loop()
    start = loop.time()
    events = await collect(scripted([("loop_timeout", 0.05, 0, ())], hosts=[hangs]))
    elapsed = loop.time() - start
    assert events == ["timeout"]
    assert cancelled == [True]
    assert 0.05 <= elapsed < 2.0


async def test_the_branches_of_a_gather_call_the_host_side_by_side_each_in_a_task_of_its_own(scripted):
    inflight = 0
    peak = 0
    tasks = []

    async def call(n):
        nonlocal inflight, peak
        inflight += 1
        peak = max(peak, inflight)
        tasks.append(asyncio.current_task())
        try:
            await asyncio.sleep(0.05)
        finally:
            inflight -= 1
        return n * 10

    events = await collect(scripted([("gather", [(0, (1,)), (0, (2,)), (0, (3,))], None)], hosts=[call]))
    assert events == [[10, 20, 30]]
    assert peak == 3
    consumer = asyncio.current_task()
    assert len({id(t) for t in tasks}) == 3
    assert all(t is not consumer for t in tasks)


async def test_hanging_branch_calls_are_abandoned_at_their_deadlines_together(scripted):
    inflight = 0
    peak = 0
    cancelled = []

    async def hangs():
        nonlocal inflight, peak
        inflight += 1
        peak = max(peak, inflight)
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            cancelled.append(True)
            raise
        finally:
            inflight -= 1

    loop = asyncio.get_running_loop()
    start = loop.time()
    events = await collect(scripted([("gather", [(0, ()), (0, ()), (0, ()), (0, ())], 0.05)], hosts=[hangs]))
    elapsed = loop.time() - start
    assert events == [["timeout"] * 4]
    assert peak == 4
    assert cancelled == [True] * 4
    assert elapsed < 2.0


async def test_a_branch_runs_in_a_copy_of_the_consumer_s_context(scripted):
    import contextvars

    var = contextvars.ContextVar("branch_var", default="unset")
    var.set("consumer")
    seen = []

    async def write(tag):
        seen.append((tag, var.get()))
        var.set(tag)
        return tag

    def read(tag):
        # A sync callable of a branch runs in the branch's context too.
        seen.append((tag, var.get()))
        return var.get()

    events = await collect(scripted([("gather", [(0, ("a",)), (0, ("b",))], None)], hosts=[write]))
    assert events == [["a", "b"]]
    assert sorted(seen) == [("a", "consumer"), ("b", "consumer")]
    assert var.get() == "consumer", "a branch's writes stay in the branch"
    seen.clear()
    events = await collect(scripted([("gather", [(0, ("c",))], None)], hosts=[read]))
    assert events == [["consumer"]]


@pytest.mark.turn_paths("runtime")
async def test_the_loop_s_thread_makes_no_wake_of_the_runtime_itself(scripted):
    """Waking a turn from the loop's thread waits on the runtime's scheduler
    mutexes; under load a preempted worker holding one keeps the loop asleep
    for milliseconds. So every wake of a turn the loop's thread causes - the
    start of the turn, an answer, an acknowledged event - goes through the
    bridge's wake relay; held, nothing of the turn moves, and the loop runs
    on."""
    from protocore._rs import native as ext

    hold = getattr(ext, "_hold_wake_relay", None)
    if hold is None:
        pytest.skip("needs a wheel built with rt-testing")

    async def host():
        return "answered"

    # What the same ticker does on this loop when nothing holds it: on Windows
    # a 5 ms sleep lasts a clock tick of about 15.6 ms, about 12 ticks in
    # 0.2 s, and a fixed bound of 10 left two ticks of room (free_loop_ticks).
    free = await free_loop_ticks(0.005, 0.2)
    hold(True)
    try:
        task = asyncio.create_task(collect(scripted([("host", 0, (), True), ("emit_range", 3)], hosts=[host])))
        ticks = await free_loop_ticks(0.005, 0.2)
        assert not task.done()
        assert ticks >= max(5, free // 2), f"the loop ran {ticks} ticks in 0.2 s, {free} when free"
    finally:
        hold(False)
    assert await asyncio.wait_for(task, 5) == ["answered", 0, 1, 2]


@pytest.mark.turn_paths("consumer")
async def test_a_turn_its_consumer_polls_needs_no_wake_of_the_runtime(scripted):
    """The consumer polls the turn in its own step: a host call and the
    events after it wake nothing on the runtime, so the turn ends even while
    the wake relay is held."""
    from protocore._rs import native as ext

    hold = getattr(ext, "_hold_wake_relay", None)
    if hold is None:
        pytest.skip("needs a wheel built with rt-testing")

    async def host():
        return "answered"

    hold(True)
    try:
        turn = scripted([("host", 0, (), True), ("emit_range", 3)], hosts=[host])
        assert await asyncio.wait_for(collect(turn), 5) == ["answered", 0, 1, 2]
    finally:
        hold(False)
