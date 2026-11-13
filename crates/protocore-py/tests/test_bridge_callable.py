# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host callable as the crate's primitive, and generators across the bridge."""
from __future__ import annotations

import asyncio
import contextvars
import threading

import pytest

from protocore._rs import native as _native
from protocore.native import run_generator
from protocore.runtime.events.envelope import TurnEvent
from protocore.runtime.events.types import EventType

pytestmark = pytest.mark.skipif(
    not hasattr(_native, "_bridge_call"), reason="a wheel without the bridge's test aids"
)

VAR = contextvars.ContextVar("bridge_callable_var", default="unset")


class _Open:
    """What ``run_generator`` opens: a stream made already."""

    def __init__(self, stream):
        self._stream = stream

    def open(self):
        return self._stream


class _Run:
    pass


async def test_a_run_fn_calls_the_host_in_the_consumers_task_with_the_run():
    run = _Run()
    seen = {}
    me = asyncio.current_task()
    VAR.set("consumer")

    def f(arg):
        seen["arg"] = arg
        seen["task"] = asyncio.current_task()
        seen["thread"] = threading.get_ident()
        seen["var"] = VAR.get()
        return "answer"

    assert await _native._bridge_call(f, run, "run_fn") == "answer"
    assert seen["arg"] is run
    assert seen["task"] is me
    assert seen["thread"] == threading.get_ident()
    assert seen["var"] == "consumer"


async def test_a_thread_safe_callable_runs_in_a_copy_of_the_consumers_context():
    """On whichever thread polls the turn, as a ``thread_safe`` object of the
    port adapters is called: what it sets in its context stays there."""
    from protocore.native import thread_safe

    seen = {}
    VAR.set("consumer")

    def f(_run):
        seen["var"] = VAR.get()
        VAR.set("callee")
        return "answer"

    assert await _native._bridge_call(thread_safe(f), _Run(), "run_fn") == "answer"
    assert seen["var"] == "consumer"
    assert VAR.get() == "consumer"


async def test_a_sync_call_does_not_await_what_the_callable_returns():
    async def f(_run):
        return "never awaited"

    value = await _native._bridge_call(f, _Run(), "run_fn")
    try:
        assert asyncio.iscoroutine(value)
    finally:
        value.close()


async def test_an_awaited_call_awaits_and_a_value_that_is_not_awaitable_is_taken():
    async def f(run):
        await asyncio.sleep(0)
        return ("awaited", run)

    run = _Run()
    assert await _native._bridge_call(f, run, "await") == ("awaited", run)
    assert await _native._bridge_call(lambda r: 7, run, "await") == 7


async def test_maybe_str_passes_none_and_the_text():
    calls = []

    def f(run, value):
        calls.append(value)
        return value

    assert await _native._bridge_call(f, _Run(), "maybe_str") == (None, "x")
    assert calls == [None, "x"]


async def test_a_primitive_without_a_context_finds_its_drive():
    me = asyncio.current_task()
    seen = []
    assert await _native._bridge_call(lambda: seen.append(asyncio.current_task()) or 3, None, "nullary") == 3
    assert seen == [me]


async def test_the_host_exception_comes_back_as_the_same_object():
    boom = KeyError("boom")

    def f(_run):
        raise boom

    with pytest.raises(KeyError) as caught:
        await _native._bridge_call(f, _Run(), "run_fn")
    assert caught.value is boom


async def test_a_cancellation_of_the_consumer_reaches_an_awaited_call():
    started = asyncio.Event()
    finished = []

    async def f(_run):
        started.set()
        try:
            await asyncio.sleep(30)
        finally:
            finished.append(True)

    task = asyncio.ensure_future(_native._bridge_call(f, _Run(), "await"))
    await started.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert finished == [True]


async def test_a_state_change_emitter_reads_the_hosts_event():
    def f(run, reason):
        return TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"reason": reason})

    event = await _native._bridge_call(f, _Run(), "emitter")
    assert event.type is EventType.STATE_CHANGED
    assert event.payload == {"reason": "why"}


def test_off_the_runtime_the_call_is_made_on_the_calling_thread():
    seen = []

    def f(arg):
        seen.append(threading.get_ident())
        return arg * 2

    assert _native._bridge_call_here(f, 21) == 42
    assert seen == [threading.get_ident()]


async def test_an_event_source_hands_on_the_hosts_own_objects_one_at_a_time():
    made = []
    progress = []

    async def source(run):
        for i in range(3):
            event = TurnEvent(type=EventType.MESSAGE_START, run_id="r", payload={"i": i})
            made.append(event)
            progress.append(i)
            yield event

    seen = []
    async for event in run_generator(None, _Open(_native._bridge_event_source(source, _Run()))):
        # No prefetch: the host's generator is exactly as far as the event.
        assert progress[-1] == len(seen)
        seen.append(event)
    assert len(seen) == 3
    assert all(a is b for a, b in zip(seen, made))


async def test_closing_the_stream_closes_the_hosts_generator():
    closed = []

    async def source(run):
        try:
            for i in range(10):
                yield TurnEvent(type=EventType.MESSAGE_START, run_id="r", payload={"i": i})
        finally:
            closed.append(True)

    gen = run_generator(None, _Open(_native._bridge_event_source(source, _Run())))
    first = await gen.__anext__()
    assert first.payload == {"i": 0}
    await gen.aclose()
    assert closed == [True]


async def test_an_error_of_the_hosts_generator_is_raised_as_itself():
    boom = ValueError("in the source")

    async def source(run):
        yield TurnEvent(type=EventType.MESSAGE_START, run_id="r", payload={})
        raise boom

    seen = []
    with pytest.raises(ValueError) as caught:
        async for event in run_generator(None, _Open(_native._bridge_event_source(source, _Run()))):
            seen.append(event)
    assert caught.value is boom
    assert len(seen) == 1


async def test_a_native_body_is_an_async_iterator_in_lockstep():
    stream = _native._bridge_native_events(4)
    seen = []
    async for event in run_generator(None, _Open(stream)):
        # The body has not run past the event the consumer holds.
        assert _native._bridge_native_progress() == len(seen)
        seen.append(event)
    assert [e.payload["i"] for e in seen] == [0, 1, 2, 3]
    assert all(isinstance(e, TurnEvent) for e in seen)
    assert _native._bridge_native_progress() == 4


async def test_a_native_body_stops_when_the_consumer_closes():
    gen = run_generator(None, _Open(_native._bridge_native_events(100)))
    await gen.__anext__()
    await gen.aclose()
    assert _native._bridge_native_progress() == 0
