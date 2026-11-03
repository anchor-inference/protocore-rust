# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""No host call and no GIL under a native lock: the host reads and writes a
native state the turn holds a lock on, and nothing waits for anything."""
from __future__ import annotations

import asyncio
import logging

from protocore._rs.native import _TestState, _TestTurn

from conftest import collect

TURNS = 1_000
ENGINES = 4
WATCHDOG_SECONDS = 30


def _policy(state, length):
    # A host policy that reads the engine's state and writes into it in the
    # middle of the turn's stretch.
    values = state.values()
    state.push(-1)
    return len(values) + length


async def _engine(state) -> None:
    for i in range(TURNS):
        turn = _TestTurn(
            [
                ("policy", 0),
                ("state_push", i),
                ("log_locked", "protocore.native.test", 10, "under the lock"),
                ("policy", 0),
                ("emit", i),
            ],
            [],
            [_policy],
            state,
        )
        assert await collect(turn) == [i]


async def test_host_code_reading_the_state_under_load_never_deadlocks():
    states = [_TestState() for _ in range(ENGINES)]
    await asyncio.wait_for(asyncio.gather(*(_engine(s) for s in states)), WATCHDOG_SECONDS)
    for state in states:
        # Per turn: two policy writes, two policy results, one push.
        assert len(state) == TURNS * 5


class _ReadingHandler(logging.Handler):
    def __init__(self, state) -> None:
        super().__init__(logging.DEBUG)
        self.state = state
        self.seen: list[int] = []

    def emit(self, record: logging.LogRecord) -> None:
        self.seen.append(len(self.state.values()))


async def test_a_log_handler_that_reads_the_state_does_not_deadlock(caplog):
    state = _TestState()
    handler = _ReadingHandler(state)
    logger = logging.getLogger("protocore.native.test")
    logger.addHandler(handler)
    caplog.set_level(logging.DEBUG, logger="protocore.native.test")
    try:
        turn = _TestTurn(
            [("state_push", 1), ("log_locked", "protocore.native.test", 10, "locked"), ("state_push", 2), ("emit", 0)],
            [],
            [],
            state,
        )
        assert await asyncio.wait_for(collect(turn), WATCHDOG_SECONDS) == [0]
    finally:
        logger.removeHandler(handler)
    assert handler.seen and handler.seen[0] >= 1
    assert [r.getMessage() for r in caplog.records if r.name == "protocore.native.test"] == ["locked"]
