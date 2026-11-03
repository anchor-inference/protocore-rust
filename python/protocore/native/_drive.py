# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The Python shape of a native turn: a real async generator over it.

``run_generator`` is what ``engine.run(msg)`` returns. Its body is one loop
over the native stream: ``await turn.next()`` is the trampoline that runs the
turn's inline calls into the host in the task iterating the generator, and
the ``finally`` closes the stream, so the turn's own ``finally`` part (the
closing snapshot) runs on ``aclose()``, on a generator dropped half-way
(the loop's asyncgen hooks close it) and after a cancellation, exactly as
the reference's generator does.

Keeping a Python generator here, instead of a native ``__anext__``, gives
``inspect.isasyncgen`` its true answer and the reference's ``athrow`` /
``aclose`` / ``GeneratorExit`` behaviour without emulation; it costs one
Python frame per event.
"""
from __future__ import annotations

from collections.abc import AsyncGenerator
from typing import Any


async def run_generator(engine: Any, start: Any) -> AsyncGenerator[Any, None]:
    """Iterate the native turn ``start`` opens; ``engine`` is only carried.

    Nothing runs when the generator is created: the turn starts at the first
    ``__anext__``, on the loop that makes it, and takes that loop and that
    task as its own.
    """
    del engine  # the stream knows its engine; the parameter keeps the shape
    turn = start.open()
    try:
        while True:
            try:
                event = await turn.next()
            except StopAsyncIteration:
                return
            yield event
    finally:
        await turn.close()


async def run_coroutine(start: Any) -> Any:
    """Await the native coroutine ``start.awaitable()`` and return its value."""
    return await start.awaitable()


__all__ = ["run_coroutine", "run_generator"]
