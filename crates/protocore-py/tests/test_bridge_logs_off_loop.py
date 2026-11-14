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
