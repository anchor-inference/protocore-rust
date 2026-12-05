# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Shared helpers of the binding's own tests (run on the installed wheel)."""
from __future__ import annotations

import asyncio
import sys
import time
from collections.abc import Callable
from typing import Any

import pytest

from protocore._rs import native as _native
from protocore.native import run_generator

#: The scripted turn is in a wheel built with the feature ``rt-testing`` (the
#: gate builds its wheel so); without it the bridge's own tests cannot run.
_TestTurn = getattr(_native, "_TestTurn", None)
_TestState = getattr(_native, "_TestState", None)
if _TestTurn is None:
    collect_ignore_glob = ["test_rt_*.py"]

#: The gate's own scripts take their locks with ``fcntl`` and start shell
#: scripts, so these modules neither import nor run on Windows. They test the
#: gate, which runs on Linux (and the platform builds' scripts on macOS too),
#: not the wheel.
if sys.platform == "win32":
    collect_ignore = [
        "test_facade_generator.py", "test_facade_source_map_untranslated.py", "test_facade_surface.py",
        "test_gate_cache.py", "test_gate_ci_handoff.py", "test_gate_ci_split.py", "test_gate_pin_run.py",
        "test_gate_scripts.py", "test_gate_verdict.py",
    ]


async def collect(turn: Any) -> list[Any]:
    """Every event of a fresh run of ``turn``."""
    return [event async for event in run_generator(None, turn)]


async def free_loop_ticks(period: float, seconds: float) -> int:
    """How often a ticker that sleeps ``period`` runs in ``seconds`` on a loop
    nothing holds: what the loop of this machine can do, the yardstick a test
    of "the loop stays free" measures against.

    A fixed count does not travel: a timer of the loop fires on the clock's
    tick, so on Windows (a tick of about 15.6 ms) a 10 ms ticker runs some 27
    times in 0.5 s where Linux runs it 49 times, and a bound of 30 failed a
    loop that was free. A held loop runs the ticker once or twice at most, so
    half of this count still tells the two apart on every platform."""
    loop = asyncio.get_running_loop()
    ticks, start = 0, loop.time()
    while loop.time() - start < seconds:
        await asyncio.sleep(period)
        ticks += 1
    return ticks


def wait_until(predicate: Callable[[], bool], timeout: float = 5.0) -> bool:
    """Poll ``predicate`` from a thread that is not the loop's."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.01)
    return predicate()


#: Who polls a turn (``rt/turn_task.rs``): the task that consumes it, in its
#: own step, or the runtime alone, as it does for a turn on a long history.
TURN_PATHS = ("consumer", "runtime")
_force_limit = getattr(_native, "_inline_max_history", None)


def pytest_configure(config: pytest.Config) -> None:
    config.addinivalue_line(
        "markers",
        "turn_paths(*paths): run the test once for each way a turn is polled ('consumer', 'runtime'); "
        "the bridge's own tests run for both unless marked",
    )


def pytest_generate_tests(metafunc: pytest.Metafunc) -> None:
    # Every test of the bridge holds on both paths; a test of another area
    # asks for them with the marker.
    marker = metafunc.definition.get_closest_marker("turn_paths")
    module = metafunc.module.__name__.rpartition(".")[2]
    if marker is None and not module.startswith(("test_rt_", "test_bridge_")):
        return
    if _force_limit is None or "turn_path" not in metafunc.fixturenames:
        return
    paths = marker.args if marker is not None else TURN_PATHS
    metafunc.parametrize("turn_path", paths, indirect=True)


@pytest.fixture(autouse=True)
def turn_path(request: pytest.FixtureRequest):
    """The path the test's turns take: ``"consumer"``, ``"runtime"``, or
    ``None`` for a test that runs on the configured one."""
    path = getattr(request, "param", None)
    if path is None or _force_limit is None:
        yield None
        return
    _force_limit(0 if path == "runtime" else 2**62)
    try:
        yield path
    finally:
        _force_limit(None)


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
