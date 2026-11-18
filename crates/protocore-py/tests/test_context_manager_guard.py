# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Session compaction's ``_guard`` against the pin's own.

Both are awaited over the same host coroutine factories and cancel events:
a call that ends, a call that raises, an event already set (the factory is
not called) and an event set while the call runs (the call is cancelled).
"""
from __future__ import annotations

import asyncio

import pytest

import protocore.runtime.context.session_compaction as session_compaction
from protocore._rs import unbuilt_names

from test_ctx_values import _load


@pytest.fixture(scope="module")
def pin():
    return _load("runtime/context/session_compaction.py")


async def _outcome(guard, make, cancel):
    try:
        return ("value", await guard(make, cancel))
    except Exception as error:  # noqa: BLE001 - the outcome is compared
        return (type(error).__name__, str(error))


def test_guard_is_built() -> None:
    assert "protocore.runtime.context.session_compaction._guard" not in set(unbuilt_names())


@pytest.mark.asyncio
async def test_guard_answers_as_the_pin(pin) -> None:
    for module in (session_compaction, pin):
        calls: list[str] = []

        async def ends() -> str:
            calls.append("ends")
            await asyncio.sleep(0)
            return "done"

        async def raises() -> str:
            calls.append("raises")
            raise ValueError("boom")

        cancelled: list[bool] = []

        async def hangs() -> str:
            calls.append("hangs")
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError:
                cancelled.append(True)
                raise
            return "never"

        got = [await _outcome(module._guard, ends, None),
               await _outcome(module._guard, ends, asyncio.Event()),
               await _outcome(module._guard, raises, None),
               await _outcome(module._guard, raises, asyncio.Event())]
        already = asyncio.Event()
        already.set()
        got.append(await _outcome(module._guard, ends, already))
        later = asyncio.Event()
        asyncio.get_running_loop().call_later(0.05, later.set)
        got.append(await _outcome(module._guard, hangs, later))
        await asyncio.sleep(0)
        if module is session_compaction:
            ours = (got, list(calls), list(cancelled))
        else:
            theirs = (got, list(calls), list(cancelled))
    assert ours[0][:4] == [("value", "done"), ("value", "done"), ("ValueError", "boom"), ("ValueError", "boom")]
    assert ours == theirs
