# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A run's usage total is held to the range its own snapshot resumes from.

One usage report is held to ``2**53 - 1`` (deviation 16 of
``docs/native.md``), and so is a run's total: a run that would count past it
ends the attempt with ``OverflowError``, nothing added, so every total a run
reaches is one ``resume_from_snapshot`` takes back (deviation 13).
"""
from __future__ import annotations

import asyncio
from typing import Any

from test_engine_surface_counter_range import LIMIT, _drain, _engine_with, _go, _Reporting


def _errors(events: list[Any]) -> list[Any]:
    return [e.payload for e in events if str(e.type.value) == "error"]


def test_a_total_past_the_range_is_refused_and_the_snapshot_resumes() -> None:
    engine = _engine_with(_Reporting({"input_tokens": LIMIT}))
    asyncio.run(_drain(engine.run(_go())))
    assert engine.total_usage.input_tokens == LIMIT
    if engine.is_terminal:
        engine.rearm()
    events = asyncio.run(_drain(engine.run(_go())))
    said = repr(_errors(events))
    assert "OverflowError" in said or "the most a native engine counts" in said, said
    assert engine.total_usage.input_tokens == LIMIT
    snapshot = engine.snapshot()
    fresh = _engine_with(_Reporting({}))
    asyncio.run(fresh.resume_from_snapshot(snapshot))
    assert fresh.total_usage.input_tokens == LIMIT
