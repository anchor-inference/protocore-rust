# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Shared helpers of the binding's own tests (run on the installed wheel)."""
from __future__ import annotations

import asyncio
import time
from collections.abc import Callable
from typing import Any

import pytest

from protocore._rs.native import _TestState, _TestTurn
from protocore.native import run_generator


async def collect(turn: Any) -> list[Any]:
    """Every event of a fresh run of ``turn``."""
    return [event async for event in run_generator(None, turn)]


def wait_until(predicate: Callable[[], bool], timeout: float = 5.0) -> bool:
    """Poll ``predicate`` from a thread that is not the loop's."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.01)
    return predicate()


@pytest.fixture
def scripted() -> Callable[..., Any]:
    """Build a ``_TestTurn``: ``scripted(steps, finally_steps, hosts, state)``."""

    def make(steps, finally_steps=(), hosts=(), state=None):
        return _TestTurn(list(steps), list(finally_steps), list(hosts), state)

    return make


@pytest.fixture
def new_state() -> Callable[[], Any]:
    return _TestState


__all__ = ["asyncio", "collect", "wait_until"]
