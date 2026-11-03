# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A native turn takes no GIL on the runtime's threads and does not hold up
the host's loop."""
from __future__ import annotations

import asyncio
import os
import time
import weakref

import pytest

import protocore.native as native

from conftest import collect

EVENTS = 10_000
TICK_SECONDS = 0.001
MAX_LAG_SECONDS = 0.002


async def test_no_gil_on_the_runtime_threads_in_a_native_turn(scripted):
    before = native.runtime_info()["worker_gil_entries"]
    events = await collect(scripted([("emit_range", EVENTS), ("sleep", 0.01), ("state_push", 1), ("emit", "end")]))
    assert len(events) == EVENTS + 1
    assert native.runtime_info()["worker_gil_entries"] == before


class _LoopHold:
    """How long each callback of the running loop held its thread.

    A callback holds the loop from its start to its end, minus the time the
    kernel kept the thread waiting on a run queue (``run_delay``, the second
    field of ``/proc/thread-self/schedstat``): being preempted by another
    process does not block the loop, waiting for a lock or the GIL does. So
    the number is the loop's blocking, not the machine's load.
    """

    def __init__(self) -> None:
        self.holds: list[int] = []
        self._fd = os.open("/proc/thread-self/schedstat", os.O_RDONLY)
        # The callback that leaves the block is still being timed after
        # __exit__: the file closes when the last timed call lets go of it.
        weakref.finalize(self, os.close, self._fd)
        self._run = asyncio.events.Handle._run

    def _queued_ns(self) -> int:
        os.lseek(self._fd, 0, os.SEEK_SET)
        return int(os.read(self._fd, 128).split()[1])

    def __enter__(self) -> "_LoopHold":
        run, queued, holds = self._run, self._queued_ns, self.holds

        def timed(handle):
            wall, waited = time.perf_counter_ns(), queued()
            try:
                return run(handle)
            finally:
                holds.append((time.perf_counter_ns() - wall) - (queued() - waited))

        asyncio.events.Handle._run = timed
        return self

    def __exit__(self, *exc) -> None:
        asyncio.events.Handle._run = self._run


async def _turn_holds(scripted) -> tuple[float, list[float]]:
    """One turn of ``EVENTS`` events: the longest hold of the loop by a
    callback (seconds) and the ticker's lateness during it, sorted."""
    loop = asyncio.get_running_loop()
    lags: list[float] = []
    stop = asyncio.Event()

    async def ticker():
        while not stop.is_set():
            due = loop.time() + TICK_SECONDS
            await asyncio.sleep(TICK_SECONDS)
            lags.append(loop.time() - due)

    tick = asyncio.create_task(ticker())
    await asyncio.sleep(0.01)
    with _LoopHold() as hold:
        events = await collect(scripted([("emit_range", EVENTS)]))
    stop.set()
    await tick
    assert len(events) == EVENTS
    assert hold.holds, "no callback ran on the loop"
    lags.sort()
    print(f"callbacks={len(hold.holds)} max_hold_ms={max(hold.holds) / 1e6:.3f} "
          f"ticks={len(lags)} p50_lag_ms={lags[len(lags) // 2] * 1000:.3f} max_lag_ms={lags[-1] * 1000:.3f}")
    return max(hold.holds) / 1e9, lags


#: Turns tried before the bound counts as missed (see below).
ATTEMPTS = 3


@pytest.mark.skipif(not os.path.exists("/proc/thread-self/schedstat"), reason="needs Linux schedstat")
async def test_the_loop_is_never_blocked_for_more_than_2_ms_by_a_turn_of_ten_thousand_events(scripted):
    # No callback - the turn's wake-ups, the consumer's steps - holds the loop
    # longer than the bound. The hold leaves out the time the kernel kept the
    # loop's thread off the CPU; what it cannot leave out is the loop's thread
    # waiting, inside a callback, for a short lock that a runtime thread holds
    # while the kernel has preempted it - on a machine saturated by other
    # processes that happens in about one turn in thirty. A turn that blocks
    # the loop by itself (work in one callback, a wait it causes) does so in
    # every attempt; so the bound holds when one of ATTEMPTS turns keeps it.
    tried = []
    for _ in range(ATTEMPTS):
        worst, lags = await _turn_holds(scripted)
        tried.append(worst)
        if worst <= MAX_LAG_SECONDS:
            break
    assert min(tried) <= MAX_LAG_SECONDS, f"every turn held the loop too long: {tried}"
    # The loop kept serving other tasks while the turn ran: the ticker woke
    # throughout it, and the median of its lateness is the loop's own (a
    # single late tick is the kernel's, which the holds account for).
    assert len(lags) >= 2, "the ticker did not run during the turn"
    assert lags[len(lags) // 2] <= MAX_LAG_SECONDS


@pytest.mark.skipif(not os.path.exists("/proc/thread-self/schedstat"), reason="needs Linux schedstat")
async def test_the_hold_measure_sees_a_callback_that_blocks_the_loop():
    loop = asyncio.get_running_loop()

    def spin() -> None:
        end = time.perf_counter() + 3 * MAX_LAG_SECONDS
        while time.perf_counter() < end:
            pass

    with _LoopHold() as hold:
        for block in (spin, lambda: time.sleep(3 * MAX_LAG_SECONDS)):
            done = loop.create_future()
            loop.call_soon(lambda b=block, d=done: (b(), d.set_result(None)))
            await done
    # Both a busy callback and one that sleeps (as on a lock) hold the loop.
    assert sorted(hold.holds)[-2] / 1e9 > MAX_LAG_SECONDS
