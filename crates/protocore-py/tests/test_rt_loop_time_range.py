# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host loop whose clock reads a time a native timer cannot hold.

A loop of the host keeps its own time (``loop.time()``): a virtual clock, a
test's loop. One that reads infinity, NaN or a negative time is taken the way
``asyncio`` takes such a deadline - never, or at once - and said as an ERROR on
``protocore.native`` naming the value; the turn goes on, never a
``PanicException``.
"""
from __future__ import annotations

import asyncio
import logging
import math

import pytest

from conftest import _TestTurn, collect


class _Loop(asyncio.SelectorEventLoop):
    reads: float | None = None

    def time(self) -> float:
        return super().time() if self.reads is None else self.reads


@pytest.mark.parametrize(
    ("reads", "expected"),
    [(math.inf, "max"), (1e30, "max"), (math.nan, 0.0), (-1.0, 0.0), (-math.inf, 0.0)],
    ids=["inf", "1e30", "nan", "negative", "-inf"],
)
def test_a_loop_time_out_of_range_is_an_error_record_not_a_panic(reads, expected, caplog) -> None:
    caplog.set_level(logging.ERROR, logger="protocore.native")

    async def go() -> list:
        loop = asyncio.get_running_loop()
        loop.reads = reads
        try:
            return await collect(_TestTurn([("loop_now",)], [], [], None))
        finally:
            loop.reads = None

    with asyncio.Runner(loop_factory=_Loop) as runner:
        events = runner.run(go())
    assert len(events) == 1
    if expected == "max":
        assert events[0] > 1.8e19
    else:
        assert events[0] == expected
    records = [r for r in caplog.records if "rt.loop_time_out_of_range" in r.getMessage()]
    assert records, caplog.text
    assert records[0].levelno == logging.ERROR
    assert "loop.time() returned " in records[0].getMessage()


def test_a_loop_time_in_range_is_read_as_it_is(caplog) -> None:
    caplog.set_level(logging.ERROR, logger="protocore.native")

    async def go() -> list:
        loop = asyncio.get_running_loop()
        loop.reads = 1234.5
        try:
            return await collect(_TestTurn([("loop_now",)], [], [], None))
        finally:
            loop.reads = None

    with asyncio.Runner(loop_factory=_Loop) as runner:
        assert runner.run(go()) == [1234.5]
    assert "rt.loop_time_out_of_range" not in caplog.text
