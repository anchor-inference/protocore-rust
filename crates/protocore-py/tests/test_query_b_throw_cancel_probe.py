# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An exception thrown into a turn and an outside ``Task.cancel()`` while the
turn handles it, asked of the pin and of the wheel.

``test_query_b_throw_probe.py`` throws at every ``yield`` of a turn's
generators. Here the task that iterates the generator is also cancelled from
outside while the turn is still handling the thrown exception: an observer of
a lifecycle coordinate calls ``task.cancel()`` the first time a coordinate
fires after the throw (a fixed point of the turn, the same on both, not a
moment of the loop), so the cancellation lands while the turn's cleanup -
the request error, the ranked recovery, the run's finalization - is under
way. The host throws once (``athrow``), or twice: again at the event the
first throw gave, when it gave one. The answer is what each call gave or
raised, the events after it, how the task ended (cancelled, the thrown
error, or something else), the coordinates the run fired - each cleanup
coordinate exactly as often as on the pin - and what the engine reads
afterwards.

Run as a script this module imports ``protocore`` from wherever ``sys.path``
finds it (the pinned checkout when its path is the first argument) and prints
one JSON object; ``test_query_b_throw_cancel_parity.py`` runs it twice.
"""
from __future__ import annotations

import asyncio
import gc
import json
import sys
import warnings
from pathlib import Path
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])
if str(Path(__file__).resolve().parent) not in sys.path:
    sys.path.append(str(Path(__file__).resolve().parent))

import test_query_b_throw_probe as throw  # noqa: E402 - after the path of the build asked

#: The cancellation the observers fire: armed by the throw, fired once.
ARM: dict[str, Any] = {}


def observe_and_cancel():
    """``throw.observe_everything``, and once armed, ``task.cancel()`` at the
    first coordinate that fires."""
    from protocore.contracts.middleware import RegistrationKind
    from protocore.contracts.types import HookEvent
    from protocore.hooks import HookManager

    registry = HookManager()
    seen = throw.FIRED[id(registry)] = []

    def observed(ctx, point) -> None:
        seen.append([point.value, throw.plain(dict(ctx.payload))])
        if ARM.get("armed") and not ARM.get("fired"):
            ARM["fired"] = point.value
            seen.append(["cancel", point.value])
            ARM["task"].cancel()

    for point in HookEvent:
        try:
            registry.register(point, RegistrationKind.observe, lambda ctx, point=point: observed(ctx, point),
                              owner="audit")
        except Exception:  # noqa: BLE001 - a coordinate that takes no observer
            pass
    return registry


throw.observe_everything = observe_and_cancel


async def iterate(opened, at: int, twice: bool) -> dict:
    e, gen = opened()
    seen: list = []
    ended: list = ["end"]
    ARM.clear()
    ARM["task"] = asyncio.current_task()

    async def thrown_in(gen) -> None:
        ARM["armed"] = True
        given = await gen.athrow(ValueError("thrown at a yield"))
        seen.append(["athrow gave", throw.event(given)])
        if twice:
            given = await gen.athrow(ValueError("thrown again"))
            seen.append(["athrow gave", throw.event(given)])

    index = 0
    try:
        async for evt in gen:
            seen.append(throw.event(evt))
            if index == at:
                await thrown_in(gen)
            index += 1
    except StopAsyncIteration:
        ended = ["stopped"]
    except BaseException as error:  # noqa: BLE001 - the answer is the error
        ended = ["raised", type(error).__name__, str(error)]
        if isinstance(error, asyncio.CancelledError):
            asyncio.current_task().uncancel()
    del gen
    gc.collect()
    for _ in range(8):
        try:
            await asyncio.sleep(0)
        except asyncio.CancelledError:
            # The cancellation landed while the generator was finalized.
            ended = [*ended, "then cancelled"]
            asyncio.current_task().uncancel()
    return {
        "events": seen,
        "ended": ended,
        "cancel_at": ARM.get("fired"),
        "fired": throw.FIRED.get(id(getattr(e, "lifecycle_hooks", None)), []),
        "engine": throw.after(e),
    }


def ask(opened, at: int, twice: bool) -> list:
    async def go():
        task = asyncio.ensure_future(iterate(opened, at, twice))
        try:
            return await asyncio.wait_for(asyncio.shield(task), throw.raw.DEADLINE_S)
        except asyncio.CancelledError:
            # The probe's own task, cancelled by the observer: the answer is
            # what the iteration recorded.
            return await task

    try:
        return ["ok", throw.plain(asyncio.run(go()))]
    except BaseException as error:  # noqa: BLE001 - the answer is the error
        return ["raised", type(error).__name__, str(error)]


GENERATORS = {name: opened for name, opened in throw.GENERATORS.items()
              if name.split(".")[0] in ("QueryEngine", "_query_raw", "_stream_one_assistant_message")}


def main() -> None:
    answers: dict[str, Any] = {}
    for name, opened in GENERATORS.items():
        whole = throw.ask(opened, None, None)
        count = len(whole[1]["events"]) if whole[0] == "ok" else 0
        for at in range(count):
            for twice in (False, True):
                answers[f"{name}.{'twice' if twice else 'once'}@{at}"] = ask(opened, at, twice)
    json.dump(answers, sys.stdout, sort_keys=True)


if __name__ == "__main__":
    main()
