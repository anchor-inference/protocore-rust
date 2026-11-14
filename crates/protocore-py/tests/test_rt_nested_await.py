# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A call of the host that waits for the turn it is a call of.

An around-handler is awaited by the turn, and its ``await next_(ctx)`` is
answered by the turn calling the wrapped tool. In the reference all of it
is one task: the tool runs nested in the handler's await
(``tool_dispatch.py:1498``). The consumer of a native turn steps one call
of the host at a time, so the tool's call has to be made while the handler's
is still being stepped - by the awaitable the handler is inside of.

Every test bounds its own wait: before this was served the turn waited for
the consumer and the consumer for the turn.
"""
from __future__ import annotations

import asyncio
import contextvars

import pytest

from conftest import collect

CV = contextvars.ContextVar("nested_await", default="unset")
#: Longer than any of these turns takes; a deadlock ends here, not in CI's.
DEADLINE = 10.0


async def _within(awaitable):
    return await asyncio.wait_for(awaitable, DEADLINE)


async def test_the_wrapped_call_is_made_while_the_handler_awaits_it(scripted):
    log = []

    async def handler(next_):
        log.append(("before", asyncio.current_task().get_name()))
        CV.set("set by the handler")
        value = await next_()
        log.append(("after", value, CV.get()))
        return ("handled", value)

    async def tool(x):
        # Nested in the handler's await: the same task, the same context.
        log.append(("tool", asyncio.current_task().get_name(), CV.get()))
        CV.set("set by the tool")
        await asyncio.sleep(0.01)
        return x * 2

    turn = scripted([("around", 0, 1, (21,)), ("emit", "end")], hosts=[handler, tool])

    async def consume():
        return await collect(turn)

    events = await _within(asyncio.create_task(consume(), name="the-consumer"))
    assert events == [("handled", 42), "end"]
    assert log == [
        ("before", "the-consumer"),
        ("tool", "the-consumer", "set by the handler"),
        ("after", 42, "set by the tool"),
    ]
    assert turn.outcomes == ["ok"]


async def test_a_wrapped_call_that_does_not_suspend(scripted):
    seen = []

    async def handler(next_):
        return [await next_(), await next_()]

    def tool(x):
        seen.append(x)
        return len(seen)

    turn = scripted([("around", 0, 1, ("x",))], hosts=[handler, tool])
    assert await _within(collect(turn)) == [[1, 2]]
    assert seen == ["x", "x"]


async def test_a_handler_that_never_asks_is_only_awaited(scripted):
    called = []

    async def handler(next_):
        await asyncio.sleep(0)
        return "refused"

    async def tool():
        called.append(1)

    turn = scripted([("around", 0, 1, ()), ("host", 1, (), False)], hosts=[handler, tool])
    assert await _within(collect(turn)) == ["refused"]
    # The call after the handler is the consumer's own again.
    assert called == [1]


async def test_the_wrapped_calls_error_comes_out_of_next(scripted):
    async def handler(next_):
        try:
            await next_()
        except ValueError as exc:
            return f"caught {exc}"
        return "not raised"

    async def tool():
        await asyncio.sleep(0)
        raise ValueError("no such file")

    turn = scripted([("around", 0, 1, ())], hosts=[handler, tool])
    assert await _within(collect(turn)) == ["caught no such file"]


async def test_a_cancellation_of_the_consumer_reaches_the_wrapped_call(scripted):
    log = []
    started = asyncio.Event()

    async def handler(next_):
        try:
            await next_()
        except asyncio.CancelledError:
            log.append("handler cancelled")
            raise
        finally:
            log.append("handler finally")

    async def tool():
        started.set()
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            log.append("tool cancelled")
            raise

    turn = scripted([("around", 0, 1, ()), ("emit", "never")], hosts=[handler, tool])
    events = []

    async def consume():
        from protocore.native import run_generator

        async for event in run_generator(None, turn):
            events.append(event)

    consumer = asyncio.create_task(consume())
    await _within(started.wait())
    consumer.cancel()
    with pytest.raises(asyncio.CancelledError):
        await _within(consumer)
    # Innermost first, as one task unwinds.
    assert log == ["tool cancelled", "handler cancelled", "handler finally"]
    assert events == []
    # The handler's call ended with the host's own CancelledError.
    assert turn.outcomes == ["port:asyncio.exceptions.CancelledError"]


async def test_a_handler_inside_a_handler(scripted):
    log = []

    async def outer(next_):
        log.append("outer before")
        value = await next_()
        log.append("outer after")
        return ("outer", value)

    async def inner_turn():
        # The wrapped call of the outer turn is itself a turn with an
        # around-handler: three awaitables deep in one task.
        async def inner(next_):
            log.append("inner before")
            value = await next_()
            log.append("inner after")
            return ("inner", value)

        async def leaf(x):
            log.append("leaf")
            await asyncio.sleep(0)
            return x

        return await collect(scripted([("around", 0, 1, ("deep",))], hosts=[inner, leaf]))

    turn = scripted([("around", 0, 1, ())], hosts=[outer, inner_turn])
    assert await _within(collect(turn)) == [("outer", [("inner", "deep")])]
    assert log == ["outer before", "inner before", "leaf", "inner after", "outer after"]


async def test_calls_after_the_handler_are_the_consumers_again(scripted):
    order = []

    async def handler(next_):
        value = await next_()
        order.append("handler done")
        return value

    async def tool(tag):
        order.append(tag)
        await asyncio.sleep(0)
        return tag

    turn = scripted(
        [
            ("around", 0, 1, ("wrapped",)),
            ("host", 1, ("plain",), True),
            ("around", 0, 1, ("wrapped again",)),
            ("host_sync", 2, ("sync",), True),
        ],
        hosts=[handler, tool, lambda tag: order.append(tag) or tag],
    )
    assert await _within(collect(turn)) == ["wrapped", "plain", "wrapped again", "sync"]
    assert order == ["wrapped", "handler done", "plain", "wrapped again", "handler done", "sync"]


async def test_a_next_awaited_from_another_task_is_refused_not_left_waiting(scripted):
    # The reference runs the wrapped call in the task that awaits `next_`.
    # Here the turn's consumer is inside the handler and cannot make the
    # call for another task: the await is refused at once.
    from protocore._rs import UnbuiltError

    called = []

    async def handler(next_):
        return await asyncio.create_task(next_())

    async def tool():
        called.append(1)

    turn = scripted([("around", 0, 1, ())], hosts=[handler, tool])
    with pytest.raises(UnbuiltError, match="from a task other than the one the handler runs in"):
        await _within(collect(turn))
    assert called == []
    assert turn.outcomes == ["port:protocore._rs.UnbuiltError"]


async def test_a_sync_handler_that_hands_next_to_another_task_is_refused_not_left_waiting(scripted):
    # A sync handler runs in the call itself, not in a step of an
    # awaitable: the `next_()` it hands to `ensure_future` was still made by
    # the call the turn's consumer is inside of.
    from protocore._rs import UnbuiltError

    called = []

    def handler(next_):
        return asyncio.ensure_future(next_())

    def tool():
        called.append(1)

    turn = scripted([("around", 0, 1, ())], hosts=[handler, tool])
    with pytest.raises(UnbuiltError, match="from a task other than the one the handler runs in"):
        await asyncio.wait_for(collect(turn), 5)
    assert called == []
    assert turn.outcomes == ["port:protocore._rs.UnbuiltError"]


async def test_a_sync_handler_that_returns_next_is_served(scripted):
    def handler(next_):
        return next_()

    def tool(x):
        return x * 2

    turn = scripted([("around", 0, 1, (21,))], hosts=[handler, tool])
    assert await _within(collect(turn)) == [42]


async def test_a_next_kept_past_its_handler_is_not_refused_for_its_task(scripted):
    kept = []

    async def handler(next_):
        kept.append(next_)
        return "returned without asking"

    async def tool():
        return "late"

    turn = scripted([("around", 0, 1, ())], hosts=[handler, tool])
    assert await _within(collect(turn)) == ["returned without asking"]
    # Awaited after the turn that made it is over, from another task: the
    # turn is not waiting for the handler, so it is not refused, and it
    # ends at once because nobody is there to answer.
    await _within(asyncio.create_task(kept[0]()))
