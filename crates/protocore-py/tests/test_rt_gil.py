# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A native turn takes no GIL on the runtime's threads and does not hold up
the host's loop."""
from __future__ import annotations

import asyncio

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


async def test_the_loop_keeps_ticking_during_a_turn_of_ten_thousand_events(scripted):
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
    events = await collect(scripted([("emit_range", EVENTS)]))
    stop.set()
    await tick
    assert len(events) == EVENTS
    assert lags, "the ticker never ran"
    print(f"ticks={len(lags)} max_lag_ms={max(lags) * 1000:.3f}")
    assert max(lags) <= MAX_LAG_SECONDS
