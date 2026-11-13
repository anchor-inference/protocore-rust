# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Native log records in Python `logging`."""
from __future__ import annotations

import logging

from protocore.native import run_generator

LOGGER = "protocore.native.logtest"


async def test_a_record_reaches_logging_before_the_next_event(scripted, caplog):
    caplog.set_level(logging.DEBUG, logger=LOGGER)
    turn = scripted([("log", LOGGER, 30, "before the event"), ("emit", 1)])
    seen = []
    async for ev in run_generator(None, turn):
        seen.append((ev, [r.getMessage() for r in caplog.records if r.name == LOGGER]))
    assert seen == [(1, ["before the event"])]
    record = next(r for r in caplog.records if r.name == LOGGER)
    assert record.levelno == logging.WARNING
    assert record.lineno == 0 and record.pathname == ""


async def test_warning_is_the_default_threshold(scripted, caplog):
    name = LOGGER + ".default"
    caplog.set_level(logging.DEBUG)  # the root; the package logger keeps WARNING
    turn = scripted([("log", name, 10, "debug"), ("log", name, 20, "info"), ("log", name, 30, "warning")])
    await turn.awaitable()
    assert [r.getMessage() for r in caplog.records if r.name == name] == ["warning"]
    assert logging.getLogger(name).level == logging.WARNING


async def test_a_level_changed_between_events_is_seen_by_the_next_one(scripted, caplog):
    name = LOGGER + ".mid"
    caplog.set_level(logging.WARNING, logger=name)
    turn = scripted([("log", name, 10, "hidden"), ("emit", 1), ("log", name, 10, "shown"), ("emit", 2)])
    async for ev in run_generator(None, turn):
        if ev == 1:
            caplog.set_level(logging.DEBUG, logger=name)
    assert [r.getMessage() for r in caplog.records if r.name == name] == ["shown"]


async def test_levels_python_has_and_tracing_does_not(scripted, caplog):
    caplog.set_level(logging.DEBUG, logger=LOGGER)
    await scripted([("log", LOGGER, 50, "critical"), ("log", LOGGER, 40, "error")]).awaitable()
    assert [(r.levelno, r.getMessage()) for r in caplog.records if r.name == LOGGER] == [
        (logging.CRITICAL, "critical"),
        (logging.ERROR, "error"),
    ]


async def test_a_record_written_under_a_lock_reaches_logging_before_the_next_event(scripted, caplog):
    # A record written while native code holds a lock is kept until the lock
    # is let go, and goes ahead of whatever the turn asks of its consumer
    # next: the event, and the turn's end.
    caplog.set_level(logging.DEBUG, logger=LOGGER)

    def said():
        return [r.getMessage() for r in caplog.records if r.name == LOGGER]

    for _ in range(50):
        caplog.clear()
        turn = scripted(
            [("log_locked", LOGGER, 30, "before the event"), ("emit", 1), ("log_locked", LOGGER, 30, "before the end")]
        )
        seen = []
        async for ev in run_generator(None, turn):
            seen.append((ev, said()))
        assert seen == [(1, ["before the event"])]
        assert said() == ["before the event", "before the end"]
