# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""protocore._rs.runtime_info(): the process counters the gate reads per node."""
from __future__ import annotations

import sys

import pytest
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


def _moved(before: dict, after: dict) -> dict:
    return {k: after[k] - before[k] for k in after if after[k] != before[k]}


async def test_a_bridge_drive_counts_as_a_drive_and_only_the_engine_counts_a_native_turn(scripted) -> None:
    # The bridge's test turn is a drive, not a turn of the native engine.
    before = _rs.runtime_info()
    assert await collect(scripted([("emit_range", 3)])) == [0, 1, 2]
    after = _rs.runtime_info()
    assert after["drives_total"] == before["drives_total"] + 1
    assert after["drives_native"] == before["drives_native"]


def test_a_python_turn_counts_as_a_drive_only() -> None:
    before = _rs.runtime_info()
    _rs.note_python_drive()
    moved = _moved(before, _rs.runtime_info())
    assert moved == {"drives_total": 1}


def _gate():
    import sys
    from pathlib import Path

    scripts = Path(__file__).resolve().parents[3] / "export" / "scripts"
    sys.path.insert(0, str(scripts))
    import run_upstream_tests

    return run_upstream_tests


@pytest.mark.skipif(sys.platform == "win32", reason="the gate's runner locks with fcntl")
async def test_the_gate_fails_a_turn_node_whose_turn_was_not_native(scripted, tmp_path, monkeypatch) -> None:
    gate = _gate()
    monkeypatch.setattr(gate, "GATE_DIR", tmp_path)
    reference = {"turns": {"tests/t.py::bridge": ["QueryEngine.run"], "tests/t.py::python": ["_query"],
                           "tests/t.py::native": ["QueryEngine.run"]}}
    before = _rs.runtime_info()
    await collect(scripted([("emit_range", 1)]))
    bridge = _moved(before, _rs.runtime_info())
    before = _rs.runtime_info()
    _rs.note_python_drive()
    python = _moved(before, _rs.runtime_info())
    # What a native engine turn moves: both counters, each in its place.
    native = {"drives_total": 1, "drives_native": 1}
    trace = {"tests/t.py::bridge": bridge, "tests/t.py::python": python, "tests/t.py::native": native}
    result = dict.fromkeys(reference["turns"], "passed")
    verdict = gate._native_path(reference, {"trace": trace}, result)
    assert verdict["not_native"] == ["tests/t.py::bridge", "tests/t.py::python"]
    assert verdict["without_native_drive"] == ["tests/t.py::bridge", "tests/t.py::python"]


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
