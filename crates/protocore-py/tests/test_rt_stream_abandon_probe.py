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
    out["provider_freed"] = provider_ref() is None
    if not close_loop:
        loop.close()
    return out


def main() -> None:
    json.dump({"loop_closed": abandoned(True), "loop_running": abandoned(False)}, sys.stdout, sort_keys=True)


if __name__ == "__main__":
    main()
