# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a turn queues for the loop before a request runs before the request is taken.

On a loaded machine the turn can push a log record (or a job of the loop) and
its next event while the consumer's task is still in the step that started
the turn or answered the previous event; that step then finds the event
without a wake-up of the loop. ``_settle_before_pop(True)`` makes the step
wait for the turn's request every time, so the order is checked
deterministically.
"""
from __future__ import annotations

import logging

import pytest

from protocore._rs import native as _native
from protocore.native import run_generator

pytestmark = pytest.mark.skipif(
    not hasattr(_native, "_settle_before_pop"), reason="a wheel without the bridge's test aids"
)

LOGGER = "protocore.native.ordertest"


@pytest.fixture
def settled():
    _native._settle_before_pop(True)
    try:
        yield
    finally:
        _native._settle_before_pop(False)


async def test_a_record_written_before_the_first_event_is_seen_with_it(settled, scripted, caplog):
    caplog.set_level(logging.DEBUG, logger=LOGGER)
    turn = scripted([("log", LOGGER, 30, "first"), ("emit", 1), ("log", LOGGER, 30, "second"), ("emit", 2)])
    seen = []
    async for event in run_generator(None, turn):
        seen.append((event, [r.getMessage() for r in caplog.records if r.name == LOGGER]))
    assert seen == [(1, ["first"]), (2, ["first", "second"])]


async def test_a_job_of_the_loop_made_before_the_first_event_has_run_by_it(settled, scripted):
    marks = []
    turn = scripted([("loop_job", 0), ("emit", 1), ("loop_job", 0), ("emit", 2)], hosts=[lambda: marks.append(True)])
    seen = []
    async for event in run_generator(None, turn):
        seen.append((event, len(marks)))
    assert seen == [(1, 1), (2, 2)]


async def test_a_record_before_the_end_of_a_coroutine_is_seen_by_its_await(settled, scripted, caplog):
    caplog.set_level(logging.DEBUG, logger=LOGGER)
    await scripted([("log", LOGGER, 40, "last")]).awaitable()
    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == ["last"]
