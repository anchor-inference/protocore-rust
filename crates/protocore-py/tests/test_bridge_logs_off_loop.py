# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A record written on a native thread never takes the GIL there.

The connection pool of ``hyper`` puts a connection back under its own mutex
and writes a record while it holds it; the loop's thread, holding the GIL,
polls a turn inline that checks a connection out of the same pool. A record
delivered at once on the writer's thread waits for the GIL under the pool's
mutex, and the two threads wait for each other for good. The writer here is a
native thread that holds a plain mutex while it writes; this thread holds the
GIL and waits for the mutex with a deadline.
"""
from __future__ import annotations

import logging

import pytest

from protocore._rs import native as _native

pytestmark = pytest.mark.skipif(
    not hasattr(_native, "_log_under_foreign_lock"), reason="a wheel without the bridge's test aids"
)

LOGGER = "protocore.native.offloop"
WAIT_SECONDS = 2.0


def test_an_own_record_under_a_foreign_lock_does_not_wait_for_the_gil(caplog):
    caplog.set_level(logging.WARNING, logger=LOGGER)

    assert _native._log_under_foreign_lock(LOGGER, True, WAIT_SECONDS) is True

    # ... and the record is not lost: a thread with the GIL delivered it.
    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == ["written under a foreign lock 0"]


def test_a_record_of_a_linked_crate_never_reaches_logging(caplog):
    caplog.set_level(1)
    caplog.set_level(1, logger="protocore")

    assert _native._log_under_foreign_lock(LOGGER, False, WAIT_SECONDS) is True

    assert not [r for r in caplog.records if "pooling idle connection" in r.getMessage()]


def test_the_records_of_one_native_thread_keep_their_order(caplog):
    caplog.set_level(logging.WARNING, logger=LOGGER)

    assert _native._log_under_foreign_lock(LOGGER, True, WAIT_SECONDS, 50) is True

    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == [
        f"written under a foreign lock {index}" for index in range(50)
    ]


def test_records_past_the_queue_are_counted_and_reported_once(caplog):
    caplog.set_level(logging.WARNING, logger="protocore.native")
    capacity = 4096

    assert _native._log_under_foreign_lock(LOGGER, True, WAIT_SECONDS, capacity + 10) is True

    kept = [r for r in caplog.records if r.name == LOGGER]
    assert len(kept) == capacity
    assert kept[-1].getMessage() == f"written under a foreign lock {capacity - 1}"
    [dropped] = [r for r in caplog.records if r.name == "protocore.native" and "dropped" in r.getMessage()]
    assert dropped.getMessage().startswith("10 log record(s) written on native threads were dropped")
    assert dropped.levelno == logging.WARNING


async def test_a_record_written_between_turns_reaches_logging_without_a_next_turn(scripted, caplog):
    """Native work that outlives its turn logs, and nobody steps a turn again.

    The record is queued on the native thread; the queue asks the loop that
    last launched native work to empty it, woken by its file descriptor.
    """
    import asyncio

    from protocore.native import run_generator

    caplog.set_level(logging.WARNING, logger=LOGGER)
    async for _ in run_generator(None, scripted([("emit", 1)])):
        pass
    _native._log_from_native_thread(LOGGER, "after the turn")
    for _ in range(200):
        if any(r.name == LOGGER for r in caplog.records):
            break
        await asyncio.sleep(0.01)
    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == ["after the turn"]


async def test_a_logger_named_by_its_record_does_not_set_the_threshold_of_the_target(scripted, caplog):
    """Records of one target reach many loggers (``py_logger``): the level of
    the logger that has the target's name must not decide which records of
    the target are built for the others."""
    from protocore.native import run_generator

    named = LOGGER + ".debug"
    caplog.set_level(logging.WARNING, logger="protocore.native")
    caplog.set_level(logging.DEBUG, logger=named)
    # A WARNING record for the logger whose name is the target.
    async for _ in run_generator(None, scripted([("log", "protocore.native", 30, "to the target's logger"), ("emit", 1)])):
        pass
    # A DEBUG record of the same target for a logger that takes DEBUG.
    async for _ in run_generator(None, scripted([("log", named, 10, "shown"), ("emit", 1)])):
        pass
    assert [r.getMessage() for r in caplog.records if r.name == named] == ["shown"]


@pytest.mark.turn_paths("consumer")
def test_a_record_written_under_a_native_lock_is_delivered_when_the_lock_goes(caplog):
    """No later record of the thread, no step of a turn: the release of the
    thread's last native lock delivers what waited under it."""
    caplog.set_level(logging.WARNING, logger=LOGGER)

    _native._log_under_native_lock(LOGGER, "under a native lock")

    assert [r.getMessage() for r in caplog.records if r.name == LOGGER] == ["under a native lock"]


@pytest.mark.turn_paths("consumer")
def test_a_drain_dropped_with_its_loop_does_not_hold_up_the_next(scripted, caplog):
    """A drain queued on a loop that goes before it runs is dropped with the
    loop's queue; the next record of a native thread schedules its own."""
    import asyncio
    import gc

    from protocore.native import run_generator

    async def turn():
        async for _ in run_generator(None, scripted([("emit", 1)])):
            pass

    caplog.set_level(logging.WARNING, logger=LOGGER)
    first = asyncio.new_event_loop()
    first.run_until_complete(turn())
    # The loop is not running: the drain waits in its queue.
    _native._log_from_native_thread(LOGGER, "queued on a loop that stopped")
    assert _native._drain_scheduled()
    first.close()
    del first
    gc.collect()
    assert not _native._drain_scheduled()

    async def later():
        await turn()
        _native._log_from_native_thread(LOGGER, "after the next turn")
        for _ in range(200):
            if any(r.getMessage() == "after the next turn" for r in caplog.records):
                break
            await asyncio.sleep(0.01)

    asyncio.run(later())
    messages = [r.getMessage() for r in caplog.records if r.name == LOGGER]
    assert messages == ["queued on a loop that stopped", "after the next turn"]
