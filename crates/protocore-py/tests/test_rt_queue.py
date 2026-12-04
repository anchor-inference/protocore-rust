# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The loop's job queue: order, wake-ups, closed loops, several loops."""
from __future__ import annotations

import asyncio
import os
import subprocess
import sys
import threading

import protocore.native as native
from protocore._rs.native import _loop_wakeup, _TestTurn

from conftest import collect, wait_until

EVENTS = 10_000


async def test_ten_thousand_events_arrive_in_order(scripted):
    assert await collect(scripted([("emit_range", EVENTS)])) == list(range(EVENTS))
    # An eventfd on Linux, a socket pair elsewhere (a loopback TCP pair on Windows).
    expected = "eventfd" if sys.platform.startswith("linux") else "socket"
    assert _loop_wakeup(asyncio.get_running_loop()) == expected


def test_two_loops_in_two_threads_at_once():
    results: dict[int, list[int]] = {}

    def run(k: int) -> None:
        turn = _TestTurn([("emit_range", 2000), ("sleep", 0.01), ("emit_range", 10)])
        results[k] = asyncio.run(collect(turn))

    threads = [threading.Thread(target=run, args=(k,)) for k in range(2)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(30)
    expected = list(range(2000)) + list(range(10))
    assert results == {0: expected, 1: expected}


class _NoReaderLoop(asyncio.SelectorEventLoop):
    def add_reader(self, *args, **kwargs):
        raise NotImplementedError("no add_reader on this loop")


def test_a_loop_without_add_reader_is_woken_threadsafe():
    loop = _NoReaderLoop()
    try:
        before = native.runtime_info()["threadsafe_wakeups"]
        events = loop.run_until_complete(collect(_TestTurn([("emit_range", 500), ("sleep", 0.01), ("emit", "end")])))
        assert events == list(range(500)) + ["end"]
        assert _loop_wakeup(loop) == "threadsafe"
        assert native.runtime_info()["threadsafe_wakeups"] > before
    finally:
        loop.close()


def test_the_threadsafe_wakeup_can_be_forced():
    code = (
        "import asyncio\n"
        "from protocore._rs.native import _TestTurn, _loop_wakeup\n"
        "from protocore.native import run_generator\n"
        "async def main():\n"
        "    out = [e async for e in run_generator(None, _TestTurn([('emit_range', 100)]))]\n"
        "    print(out == list(range(100)), _loop_wakeup(asyncio.get_running_loop()))\n"
        "asyncio.run(main())\n"
    )
    env = dict(os.environ, PROTOCORE_RT_WAKEUP="threadsafe")
    out = subprocess.run([sys.executable, "-c", code], env=env, capture_output=True, text=True, check=True)
    assert out.stdout.split() == ["True", "threadsafe"]


def test_a_closed_loop_ends_the_turn_with_host_loop_closed_instead_of_hanging():
    async def tool():
        await asyncio.sleep(30)

    turn = _TestTurn([("emit", 1), ("sleep", 0.1), ("host", 0, (), False)], [], [tool])
    loop = asyncio.new_event_loop()
    stream = turn.open()

    async def next_event():
        return await stream.next()

    async def start_waiting():
        # A consumer task waiting for the next event when the loop closes.
        task = loop.create_task(next_event())
        await asyncio.sleep(0.02)
        return task

    assert loop.run_until_complete(next_event()) == 1
    pending = loop.run_until_complete(start_waiting())
    loop.close()
    assert wait_until(lambda: turn.outcomes != [], timeout=10)
    assert turn.outcomes == ["port:protocore.native.HostLoopClosed"]
    del pending
