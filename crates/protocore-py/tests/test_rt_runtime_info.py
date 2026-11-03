# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""protocore._rs.runtime_info(): the process counters the gate reads per node."""
from __future__ import annotations

from protocore import _rs

from conftest import collect

NAMES = ["drives_native", "drives_total", "inline_host_calls", "branch_host_tasks", "sync_direct_calls",
         "py_enter_on_workers"]


def test_every_counter_is_there_as_an_int() -> None:
    info = _rs.runtime_info()
    assert list(info) == NAMES
    assert all(type(v) is int and v >= 0 for v in info.values())


def test_the_counters_never_go_down() -> None:
    first = _rs.runtime_info()
    second = _rs.runtime_info()
    assert all(second[k] >= first[k] for k in NAMES)


def test_each_call_is_a_new_dict() -> None:
    info = _rs.runtime_info()
    info["drives_native"] = -1
    assert _rs.runtime_info()["drives_native"] >= 0


async def test_a_drive_counts_as_native(scripted) -> None:
    before = _rs.runtime_info()
    assert await collect(scripted([("emit_range", 3)])) == [0, 1, 2]
    after = _rs.runtime_info()
    assert after["drives_native"] == before["drives_native"] + 1
    assert after["drives_total"] - before["drives_total"] == after["drives_native"] - before["drives_native"]


async def test_host_calls_are_counted_by_kind(scripted) -> None:
    calls: list[str] = []

    async def tool() -> str:
        calls.append("inline")
        return "done"

    before = _rs.runtime_info()
    await collect(scripted([("host", 0, (), False), ("task", 0, (), False)], [], [tool]))
    after = _rs.runtime_info()
    assert calls == ["inline", "inline"]
    assert after["inline_host_calls"] > before["inline_host_calls"]
    assert after["branch_host_tasks"] > before["branch_host_tasks"]
