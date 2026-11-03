# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A native turn takes no GIL on the runtime's threads and does not hold up
the host's loop."""
from __future__ import annotations

import asyncio
import gc
import mmap
import os
import resource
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
    """How long each callback of the running loop held its thread, and how
    many page faults the thread took meanwhile.

    A callback holds the loop from its start to its end, minus the time the
    kernel kept the thread waiting on a run queue (``run_delay``, the second
    field of ``/proc/thread-self/schedstat``): being preempted by another
    process does not block the loop, waiting for a lock or the GIL does. So
    the number is the loop's blocking, not the machine's load. A callback
    whose thread made no voluntary context switch never waited: its hold is
    the CPU time it took (``thread_time_ns``). The faults
    (minor and major, ``getrusage(RUSAGE_THREAD)``) tell a callback the
    kernel put to sleep inside a page fault - a page being moved by memory
    compaction, or read back from swap - from one that waited on its own.
    """

    def __init__(self) -> None:
        self.holds: list[tuple[int, int]] = []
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
        usage, thread = resource.getrusage, resource.RUSAGE_THREAD

        cpu = time.thread_time_ns

        def timed(handle):
            before = usage(thread)
            wall, waited, ran = time.perf_counter_ns(), queued(), cpu()
            try:
                return run(handle)
            finally:
                held = (time.perf_counter_ns() - wall) - (queued() - waited)
                ran = cpu() - ran
                after = usage(thread)
                if after.ru_nvcsw == before.ru_nvcsw:
                    # The thread never went to sleep: it ran or was kept off
                    # the CPU by the kernel. Its own CPU time is the hold;
                    # the rest is preemption that run_delay does not always
                    # show (seen under load: 2-5 ms gaps with no sleep, one
                    # involuntary switch and no CPU time of the thread).
                    held = min(held, ran)
                holds.append((held, after.ru_minflt - before.ru_minflt + after.ru_majflt - before.ru_majflt))

        asyncio.events.Handle._run = timed
        return self

    def __exit__(self, *exc) -> None:
        asyncio.events.Handle._run = self._run


async def _turn_holds(scripted, block=None) -> tuple[list[tuple[int, int]], list[float]]:
    """One turn of ``EVENTS`` events: the holds of the loop by its callbacks
    (``(ns, page faults)``) and the ticker's lateness during it, sorted.
    ``block``, when given, runs as one more callback of the loop meanwhile."""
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
        if block is not None:
            loop.call_soon(block)
        events = await collect(scripted([("emit_range", EVENTS)]))
    stop.set()
    await tick
    assert len(events) == EVENTS
    assert hold.holds, "no callback ran on the loop"
    lags.sort()
    worst = max(hold.holds)
    print(f"callbacks={len(hold.holds)} max_hold_ms={worst[0] / 1e6:.3f} faults_in_it={worst[1]} "
          f"ticks={len(lags)} p50_lag_ms={lags[len(lags) // 2] * 1000:.3f} max_lag_ms={lags[-1] * 1000:.3f}")
    return hold.holds, lags


#: Turns measured.
TURNS = 4
#: Turns of TURNS in which a callback may exceed the bound while the kernel
#: served page faults of the loop's thread (see the test below).
FAULT_TURNS_FORGIVEN = 1


def _missed(turns: list[list[tuple[int, int]]]) -> str:
    """Why the turns' holds miss the bound (empty when they keep it).

    A callback over the bound that took no page fault blocked the loop by
    itself - work, a lock, the GIL - and is never forgiven, in any turn. One
    that did take faults may have slept in the kernel's page fault (memory
    compaction moving the page, swap) rather than on the bridge; that is
    forgiven in at most FAULT_TURNS_FORGIVEN of the turns: a cause that
    recurs from turn to turn is the turn's, whatever the faults say.
    """
    bound = MAX_LAG_SECONDS * 1e9
    held = [(i, ns) for i, holds in enumerate(turns) for ns, faults in holds if ns > bound and not faults]
    if held:
        return "a callback held the loop without a page fault: " + ", ".join(
            f"turn {i} {ns / 1e6:.3f} ms" for i, ns in held)
    faulted = [i for i, holds in enumerate(turns) if any(ns > bound and faults for ns, faults in holds)]
    if len(faulted) > FAULT_TURNS_FORGIVEN:
        return (f"callbacks over the bound in {len(faulted)} of {len(turns)} turns (each with page faults; "
                f"{FAULT_TURNS_FORGIVEN} forgiven): turns {faulted}")
    return ""


async def _measured_turns(scripted, blocks=()) -> tuple[list[list[tuple[int, int]]], list[float]]:
    # A warm-up turn first, not measured: the first turn of a process builds
    # the runtime and starts its threads, once; the bound is for the turns.
    await collect(scripted([("emit_range", 10)]))
    # The objects alive before the turns (the test session's: pytest, the
    # modules) are moved out of the collector's reach: a full collection
    # then walks what the turns made, not the session's heap (alone, ~9 ms
    # in a callback of the first big turn of a fresh session).
    gc.collect()
    gc.freeze()
    turns, lags = [], []
    try:
        for i in range(TURNS):
            holds, turn_lags = await _turn_holds(scripted, blocks[i] if i < len(blocks) else None)
            turns.append(holds)
            lags += turn_lags
    finally:
        gc.unfreeze()
    lags.sort()
    return turns, lags


@pytest.mark.skipif(not os.path.exists("/proc/thread-self/schedstat"), reason="needs Linux schedstat")
async def test_the_loop_is_never_blocked_for_more_than_2_ms_by_a_turn_of_ten_thousand_events(scripted):
    # No callback - the turn's wake-ups, the consumer's steps - holds the loop
    # longer than the bound. The hold leaves out the time the kernel kept the
    # loop's thread off the CPU; what it cannot leave out is the kernel
    # putting the thread to sleep inside a page fault, which on a machine
    # whose memory is being compacted (parallel builds) happens in a turn in
    # thirty or so. Such a callback took page faults; one turn of TURNS may
    # have it. A callback without a fault over the bound fails at once.
    turns, lags = await _measured_turns(scripted)
    missed = _missed(turns)
    assert not missed, missed
    # The loop kept serving other tasks while the turns ran: the ticker woke
    # throughout them, and the median of its lateness is the loop's own (a
    # single late tick is the kernel's, which the holds account for).
    assert len(lags) >= 2 * TURNS, "the ticker did not run during the turns"
    assert lags[len(lags) // 2] <= MAX_LAG_SECONDS


def _sleep_block(seconds: float, pages: int = 0):
    def block() -> None:
        if pages:
            fresh = mmap.mmap(-1, pages * mmap.PAGESIZE)
            for page in range(pages):
                fresh[page * mmap.PAGESIZE] = 1
            fresh.close()
        time.sleep(seconds)

    return block


@pytest.mark.skipif(not os.path.exists("/proc/thread-self/schedstat"), reason="needs Linux schedstat")
async def test_a_hold_in_every_second_turn_misses_the_bound(scripted):
    # The control of the scheme above: a 6 ms wait on the loop in every
    # second turn is a blocking of the loop, not noise, and is not forgiven.
    hold = _sleep_block(3 * MAX_LAG_SECONDS)
    turns, _ = await _measured_turns(scripted, [None, hold] * (TURNS // 2))
    assert "without a page fault" in _missed(turns)
    # Even when the waiting callback takes page faults of its own, a hold
    # that comes back turn after turn is the turn's.
    faulting = _sleep_block(3 * MAX_LAG_SECONDS, pages=64)
    turns, _ = await _measured_turns(scripted, [faulting, None] * (TURNS // 2))
    assert "each with page faults" in _missed(turns)
    # One such turn of TURNS is what the kernel's compaction looks like.
    turns, _ = await _measured_turns(scripted, [faulting])
    assert _missed(turns) == ""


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
    # Both a busy callback and one that sleeps (as on a lock) hold the loop,
    # and neither took a page fault.
    worst = sorted(hold.holds)[-2:]
    assert worst[0][0] / 1e9 > MAX_LAG_SECONDS
    assert [faults for _, faults in worst] == [0, 0]
    with _LoopHold() as hold:
        done = loop.create_future()
        loop.call_soon(lambda: (_sleep_block(0, pages=64)(), done.set_result(None)))
        await done
    # A callback that touches fresh pages is seen taking the faults.
    assert max(faults for _, faults in hold.holds) >= 64
