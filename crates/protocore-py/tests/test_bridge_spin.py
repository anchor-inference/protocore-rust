# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The spin across a drive's handshake: on by default, off by the variable, lockstep kept."""
from __future__ import annotations

import os
import subprocess
import sys
import textwrap

import pytest

from protocore._rs import native as _native
from protocore.native import run_generator, runtime_info

pytestmark = pytest.mark.skipif(
    not hasattr(_native, "_TestTurn"), reason="a wheel without the bridge's test aids"
)


async def test_a_turn_of_many_events_hands_most_of_them_over_by_a_spin(scripted):
    before = runtime_info()
    seen = [event async for event in run_generator(None, scripted([("emit_range", 2000)]))]
    after = runtime_info()
    assert seen == list(range(2000))
    if after["spin_us"] == 0:
        return
    # Each event is two waits (the turn's for the answer, the consumer's for
    # the next request); a spin ends most of them, so far fewer wake-ups.
    assert after["spin_hits"] - before["spin_hits"] > 1000
    assert after["eventfd_wakeups"] - before["eventfd_wakeups"] < 1000


def test_zero_turns_the_spin_off():
    code = textwrap.dedent(
        """
        import asyncio
        from protocore._rs import native
        from protocore.native import run_generator, runtime_info

        async def main():
            turn = native._TestTurn([("emit_range", 300)], [], [], None)
            return [e async for e in run_generator(None, turn)]

        assert asyncio.run(main()) == list(range(300))
        info = runtime_info()
        print(info["spin_us"], info["spin_hits"], info["spin_misses"])
        """
    )
    env = dict(os.environ, PROTOCORE_RT_SPIN_US="0")
    out = subprocess.run([sys.executable, "-c", code], env=env, capture_output=True, text=True, check=True)
    assert out.stdout.split() == ["0", "0", "0"]
