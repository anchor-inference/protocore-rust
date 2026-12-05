# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A turn's stream left after its first event, in a cycle through the task
that stepped it, asked of the pin and of the wheel.

A task steps ``_query_raw(engine)`` once and keeps the generator on itself
(``Task -> generator -> Task`` on the wheel, where the native stream holds its
consumer's task); nothing else holds the task, the generator or the engine.
Once the collector ran - the loop closed, or still running - the answer is
whether the task, the engine and its provider were freed, the engine's state
and the lifecycle coordinates the run fired.

Run as a script this module imports ``protocore`` from wherever ``sys.path``
finds it (the pinned checkout when its path is the first argument) and prints
one JSON object; collected by pytest it asks nothing
(``test_rt_stream_cycles.py`` runs it twice and compares).
"""
from __future__ import annotations

import asyncio
import gc
import json
import sys
import time
import warnings
import weakref
from pathlib import Path

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])
if str(Path(__file__).resolve().parent) not in sys.path:
    sys.path.append(str(Path(__file__).resolve().parent))


def abandoned(close_loop: bool) -> dict:
    import test_query_b_throw_probe as probe
    from protocore.runtime import query

    e = probe.text_engine()
    fired = probe.FIRED[id(e.lifecycle_hooks)]
    loop = asyncio.new_event_loop()

    async def step():
        gen = query._query_raw(e)
        first = await gen.__anext__()
        asyncio.current_task().kept = gen
        return first.type.value

    task = loop.create_task(step())
    loop.run_until_complete(task)
    first = task.result()
    task_ref, engine_ref, provider_ref = weakref.ref(task), weakref.ref(e), weakref.ref(e.llm)
    del task
    if close_loop:
        loop.close()
    gc.collect()
    if not close_loop:
        for _ in range(5):
            loop.run_until_complete(asyncio.sleep(0))
        gc.collect()
    out = {"first": first, "task_freed": task_ref() is None, "state": e.state.value,
           "fired": [point for point, _ in fired]}
    del e
    gc.collect()
    out["engine_freed"] = engine_ref() is None
    # A native turn that still waited for its consumer when the loop closed lets its provider go when the drive's
    # watchdog finds the loop closed (rt/drive.rs, WATCHDOG, half a second), on a worker: freed then, not leaked.
    # Whether the turn got that far before the close is the runner's timing (on a hosted Windows runner it did not).
    deadline = time.monotonic() + 5
    while provider_ref() is not None and time.monotonic() < deadline:
        time.sleep(0.05)
        gc.collect()
    out["provider_freed"] = provider_ref() is None
    if not close_loop:
        loop.close()
    return out


def without_the_collector(count: int = 20) -> dict:
    """``count`` turns left mid-way so on one running loop, the collector
    switched off: which of the tasks, engines and providers their last
    reference freed, and the state and lifecycle coordinates of the first
    engine once the loop ran on."""
    import test_query_b_throw_probe as probe
    from protocore.runtime import query

    loop = asyncio.new_event_loop()
    refs: list[tuple[weakref.ref, weakref.ref, weakref.ref]] = []
    first_engine = None

    async def step(e):
        gen = query._query_raw(e)
        await gen.__anext__()
        asyncio.current_task().kept = gen

    gc.collect()
    gc.disable()
    try:
        for index in range(count):
            e = probe.text_engine()
            if index == 0:
                first_engine = e
            task = loop.create_task(step(e))
            loop.run_until_complete(task)
            refs.append((weakref.ref(task), weakref.ref(e), weakref.ref(e.llm)))
            del task, e
        for _ in range(5):
            loop.run_until_complete(asyncio.sleep(0))
        fired = probe.FIRED[id(first_engine.lifecycle_hooks)]
        out = {
            "tasks_alive": sum(t() is not None for t, _, _ in refs),
            "engines_alive": sum(e() is not None for _, e, _ in refs[1:]),
            "providers_alive": sum(p() is not None for _, _, p in refs[1:]),
            "state": first_engine.state.value,
            "fired": [point for point, _ in fired],
        }
    finally:
        gc.enable()
        loop.close()
    return out


def main() -> None:
    json.dump({"loop_closed": abandoned(True), "loop_running": abandoned(False),
               "without_the_collector": without_the_collector()}, sys.stdout, sort_keys=True)


if __name__ == "__main__":
    main()
