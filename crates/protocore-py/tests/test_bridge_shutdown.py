# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The interpreter shuts down cleanly while threads of the runtime want the GIL."""
from __future__ import annotations

import os
import subprocess
import sys
import textwrap

import pytest

from protocore._rs import native as _native

pytestmark = pytest.mark.skipif(
    not hasattr(_native, "_enter_from_a_worker"), reason="a wheel without the bridge's test aids"
)

RUNS = 20


def _run(code: str, **env: str) -> list[int]:
    full = dict(os.environ, **env)
    return [
        subprocess.run([sys.executable, "-c", code], env=full, capture_output=True, text=True).returncode
        for _ in range(RUNS)
    ]


def test_workers_that_ask_for_the_gil_at_exit_do_not_crash_the_interpreter():
    code = textwrap.dedent(
        """
        import asyncio, atexit
        from protocore._rs import native
        from protocore.native import run_generator

        async def main():
            return [e async for e in run_generator(None, native._TestTurn([("emit_range", 10)]))]

        assert asyncio.run(main()) == list(range(10))
        atexit.register(native._enter_from_a_worker, 64)
        """
    )
    assert _run(code) == [0] * RUNS


def test_the_threadsafe_wakeup_ends_cleanly_at_exit():
    code = textwrap.dedent(
        """
        import asyncio
        from protocore._rs import native
        from protocore.native import run_generator

        async def main():
            return [e async for e in run_generator(None, native._TestTurn([("emit_range", 100)]))]

        assert asyncio.run(main()) == list(range(100))
        """
    )
    assert _run(code, PROTOCORE_RT_WAKEUP="threadsafe") == [0] * RUNS
