# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The process's runtime: workers, fork, and the package around it."""
from __future__ import annotations

import os
import subprocess
import sys

import pytest

import protocore.native as native
from protocore._rs import _Unbuilt

from conftest import collect

TURN = (
    "import asyncio\n"
    "from protocore._rs.native import _TestTurn\n"
    "from protocore.native import run_generator, runtime_info\n"
    "async def turn():\n"
    "    return [e async for e in run_generator(None, _TestTurn([('emit_range', 50), ('sleep', 0.01)]))]\n"
)


def _python(code: str, **env: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-c", code],
        env=dict(os.environ, **env),
        capture_output=True,
        text=True,
        # A child that hangs (a turn, a forked child the parent waits for)
        # fails the test with TimeoutExpired instead of holding the run.
        timeout=120,
    )


def test_the_runtime_is_built_at_the_first_turn_not_at_import():
    out = _python(
        TURN
        + "info = runtime_info()\n"
        + "print(info['runtimes_built'], info['workers'])\n"
        + "assert asyncio.run(turn()) == list(range(50))\n"
        + "info = runtime_info()\n"
        + "print(info['runtimes_built'], info['workers'])\n",
        PROTOCORE_TOKIO_WORKERS="3",
    )
    assert out.returncode == 0, out.stderr
    assert out.stdout.split() == ["0", "None", "1", "3"]


def test_the_default_worker_count_is_capped():
    out = _python(TURN + "asyncio.run(turn()); print(runtime_info()['workers'])", PROTOCORE_TOKIO_WORKERS="")
    assert out.returncode == 0, out.stderr
    assert 1 <= int(out.stdout) <= min(4, os.cpu_count() or 1)


def test_a_bad_worker_count_is_an_error_of_the_first_turn():
    out = _python(TURN + "asyncio.run(turn())", PROTOCORE_TOKIO_WORKERS="many")
    assert out.returncode != 0
    assert "PROTOCORE_TOKIO_WORKERS must be a positive integer" in out.stderr


@pytest.mark.skipif(not hasattr(os, "fork"), reason="fork() only")
def test_a_forked_child_builds_its_own_runtime_and_runs_a_turn():
    code = (
        TURN
        + "import os\n"
        + "assert asyncio.run(turn()) == list(range(50))\n"
        + "parent = runtime_info()\n"
        + "pid = os.fork()\n"
        + "if pid == 0:\n"
        + "    import signal\n"
        + "    signal.alarm(20)\n"
        + "    ok = asyncio.run(turn()) == list(range(50))\n"
        + "    info = runtime_info()\n"
        + "    os._exit(0 if ok and info['runtime_pid'] == os.getpid() and info['runtimes_built'] == parent['runtimes_built'] + 1 else 3)\n"
        + "_, status = os.waitpid(pid, 0)\n"
        + "assert asyncio.run(turn()) == list(range(50))\n"
        + "print(os.waitstatus_to_exitcode(status), runtime_info()['runtime_pid'] == os.getpid())\n"
    )
    out = _python(code)
    assert out.returncode == 0, out.stderr
    assert out.stdout.split() == ["0", "True"]


@pytest.mark.skipif(not hasattr(os, "fork"), reason="fork() only")
def test_a_child_forked_while_the_wake_relay_is_armed_still_runs_turns():
    # The loop's thread queues a wake for the relay thread and arms it; a
    # fork() before the relay takes the job leaves the child's relay armed
    # with the parent's job queued. The child must still run its turns (and
    # cancel them), and the parent's job is not run in the child.
    code = (
        TURN
        + "import os, signal\n"
        + "from protocore._rs.native import _arm_wake_relay, _armed_job_ran_in, _hold_wake_relay\n"
        + "assert asyncio.run(turn()) == list(range(50))\n"
        + "_arm_wake_relay()\n"
        + "pid = os.fork()\n"
        + "if pid == 0:\n"
        + "    signal.alarm(20)\n"
        + "    try:\n"
        + "        ok = asyncio.run(asyncio.wait_for(turn(), 5)) == list(range(50))\n"
        + "    except asyncio.TimeoutError:\n"
        + "        os._exit(4)\n"
        + "    os._exit(0 if ok and _armed_job_ran_in() == 0 else 3)\n"
        + "_, status = os.waitpid(pid, 0)\n"
        + "_hold_wake_relay(False)\n"
        + "assert asyncio.run(turn()) == list(range(50))\n"
        + "print(os.waitstatus_to_exitcode(status), _armed_job_ran_in() == os.getpid())\n"
    )
    out = _python(code)
    assert out.returncode == 0, out.stderr
    assert out.stdout.split() == ["0", "True"]


def test_the_package_imports_with_no_stand_in():
    assert not any(isinstance(getattr(native, name), _Unbuilt) for name in native.__all__)
    # thread_safe is built: the extension's own function, marking and
    # returning the object it is given.
    assert not isinstance(native.thread_safe, _Unbuilt)
    assert native.thread_safe is native._ext.thread_safe
    assert type(native.thread_safe).__name__ == "builtin_function_or_method"
    marked = type("Marked", (), {})()
    assert native.thread_safe(marked) is marked
    assert set(native.__all__) <= set(dir(native))


async def test_turns_are_counted(scripted):
    before = native.runtime_info()
    await collect(scripted([("emit", 1)]))
    after = native.runtime_info()
    assert after["turns_started"] == before["turns_started"] + 1
    assert after["turns_finished"] == before["turns_finished"] + 1
