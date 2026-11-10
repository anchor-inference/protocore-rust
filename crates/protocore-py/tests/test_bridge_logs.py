# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An error a native record carries reaches `logging` as `exc_info`."""
from __future__ import annotations

import logging

import pytest

from protocore._rs import native as _native
from protocore.native import run_generator

pytestmark = pytest.mark.skipif(
    not hasattr(_native, "_log_exc_info"), reason="a wheel without the bridge's test aids"
)

LOGGER = "protocore.native.exctest"


def _raised(exc: BaseException) -> BaseException:
    try:
        raise exc
    except BaseException as caught:  # noqa: BLE001 - the test raises it on purpose
        return caught


def test_the_hosts_exception_is_the_records_exc_info_with_its_traceback(caplog):
    caplog.set_level(logging.WARNING, logger=LOGGER)
    exc = _raised(RecursionError("too deep"))
    _native._log_exc_info(LOGGER, "query.stream_crashed", exc)
    [record] = [r for r in caplog.records if r.name == LOGGER]
    assert record.getMessage() == "query.stream_crashed"
    assert record.exc_info is not None
    assert record.exc_info[0] is RecursionError
    assert record.exc_info[1] is exc
    assert record.exc_info[2] is exc.__traceback__
    assert "RecursionError: too deep" in caplog.text
    assert "Traceback" in caplog.text


def test_a_native_error_is_an_exception_of_its_class(caplog):
    caplog.set_level(logging.WARNING, logger=LOGGER)
    _native._log_exc_info(LOGGER, "native", _raised(LookupError("k")), native=True)
    [record] = [r for r in caplog.records if r.name == LOGGER]
    assert record.exc_info is not None
    assert record.exc_info[0] is LookupError
    assert record.exc_info[1].args == ("k",)


def test_a_record_below_the_level_builds_no_exc_info(caplog):
    caplog.set_level(logging.ERROR, logger=LOGGER)
    _native._log_exc_info(LOGGER, "hidden", _raised(ValueError("v")))
    assert [r for r in caplog.records if r.name == LOGGER] == []


async def test_a_record_of_a_turn_carries_the_exception_before_the_next_event(scripted, caplog):
    caplog.set_level(logging.WARNING, logger=LOGGER)
    exc = _raised(RuntimeError("kaboom"))
    turn = scripted([("log_exc", LOGGER, "query.internal_error", exc), ("emit", 1)])
    seen = []
    async for event in run_generator(None, turn):
        seen.append((event, [r.exc_info for r in caplog.records if r.name == LOGGER]))
    [(event, [info])] = seen
    assert event == 1
    assert info[0] is RuntimeError and info[1] is exc and info[2] is exc.__traceback__
