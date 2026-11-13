# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The benchmark gate: a target passes only on a native turn that meets it."""
from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]


def _bench_gate():
    sys.path.insert(0, str(ROOT / "bench"))
    spec = importlib.util.spec_from_file_location("_bench_gate", ROOT / "bench" / "bench_gate.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _baseline() -> dict:
    return json.loads((ROOT / "bench" / "baseline.json").read_text(encoding="utf-8"))


#: Turns a row of the fake runs (the snapshot rows run none).
TURNS = 6


def _turn(values: dict[str, float | str], native_drives: int | None, python_rows: tuple[str, ...] = ()) -> dict:
    """A ``turn_bench.py`` result: every row native when ``native_drives``,
    except the rows named in ``python_rows``, which ran on the Python loop."""
    results = []
    for name, value in values.items():
        row = {"name": name, "samples": [value]} if not isinstance(value, str) else {"name": name, "unavailable": value}
        turns = 0 if name.startswith("snapshot") else TURNS
        native = bool(native_drives) and name not in python_rows
        row.update(turns=turns, drives_native=turns if native else 0, drives_total=turns, native_code=native)
        results.append(row)
    return {"config": {"native_drives": native_drives}, "results": results}


def _numbers(turn_ms: float, hold_ms: float, snap_ms: float, rss: tuple[float, float]) -> dict:
    out = {f"turn text h={s}": turn_ms for s in (0, 1000, 3000)}
    out.update({f"turn one tool call h={s}": turn_ms for s in (0, 1000, 3000)})
    out.update({"loop hold max h=3000": hold_ms, "snapshot repeated h=3000": snap_ms,
                "rss after history h=3000": rss[0], "rss after 20 turns h=3000": rss[1]})
    return out


def _states(turn: dict) -> dict[str, str]:
    return {v["target"]: v["state"] for v in _bench_gate().judge_targets(turn, _baseline())}


def test_the_baseline_holds_the_owners_targets_and_the_reference_numbers():
    baseline = _baseline()
    assert baseline["targets"] == {"approved": "2026-11-03", "turn_ms_max": 5.0, "loop_hold_ms_max": 2.0,
                                   "snapshot_repeat_ms_max": 5.0, "memory_growth_max": 0.1}
    reference = baseline["reference"]["turn_bench"]
    for name in ("turn text h=0", "turn text h=1000", "turn text h=3000", "loop hold max h=3000",
                 "snapshot repeated h=3000", "rss after history h=3000", "rss after 20 turns h=3000"):
        assert isinstance(reference[name], float), name


def test_a_scenario_that_reaches_a_stand_in_is_not_yet_native():
    unbuilt = {name: "protocore.runtime.query_engine.QueryEngine is not built yet"
               for name in _numbers(1, 1, 1, (1, 1))}
    assert set(_states(_turn(unbuilt, 0)).values()) == {"not yet native"}


def test_numbers_within_the_targets_do_not_pass_without_a_native_turn():
    # The Python loop on the wheel may well be fast; it is still not the native turn.
    assert set(_states(_turn(_numbers(1.0, 0.5, 1.0, (100, 104)), 0)).values()) == {"not yet native"}


def test_a_native_turn_passes_or_misses_each_target_on_its_own():
    assert set(_states(_turn(_numbers(4.9, 1.9, 4.9, (100, 109)), 3)).values()) == {"pass"}
    missed = _states(_turn(_numbers(5.1, 2.1, 5.1, (100, 111)), 3))
    assert missed == {"turn": "miss", "loop": "miss", "snapshot": "miss", "memory": "miss"}
    shrunk = _states(_turn(_numbers(1.0, 1.0, 1.0, (100, 89)), 3))
    assert shrunk["memory"] == "miss"


def test_each_target_is_judged_on_its_own_scenarios_being_native():
    # One native scenario in a run does not make the others native: a
    # target over a scenario still on the Python loop is not yet native,
    # however fast the Python numbers are.
    fast = _numbers(1.0, 0.5, 1.0, (100, 104))
    tools_on_python = _states(_turn(fast, 3, python_rows=tuple(n for n in fast if n.startswith("turn one tool"))))
    assert tools_on_python == {"turn": "not yet native", "loop": "pass", "snapshot": "pass", "memory": "pass"}
    only_text_native = _states(_turn(fast, 3, python_rows=tuple(n for n in fast if not n.startswith("turn text"))))
    assert set(only_text_native.values()) == {"not yet native"}
    snapshot_in_python = _states(_turn(fast, 3, python_rows=("snapshot repeated h=3000",)))
    assert snapshot_in_python["snapshot"] == "not yet native"
    assert snapshot_in_python["turn"] == "pass"


def test_a_scenario_is_native_only_when_every_one_of_its_turns_was():
    native = _bench_gate().scenario_native
    assert native({"turns": 6, "drives_native": 6, "drives_total": 6}) == (True, "")
    # One turn of six on the Python loop.
    assert not native({"turns": 6, "drives_native": 5, "drives_total": 6})[0]
    # Every turn native, and a Python turn besides.
    assert not native({"turns": 6, "drives_native": 6, "drives_total": 7})[0]
    # Native drives that are not this row's turns.
    assert not native({"turns": 6, "drives_native": 7, "drives_total": 7})[0]
    # The reference, or a runtime without the counters.
    assert not native({"turns": 6, "drives_native": None, "drives_total": None})[0]
    # A row without a turn: the extension's call, nothing driven.
    assert native({"turns": 0, "drives_native": 0, "drives_total": 0, "native_code": True}) == (True, "")
    assert not native({"turns": 0, "drives_native": 0, "drives_total": 0, "native_code": False})[0]
    assert not native({"turns": 0, "drives_native": 0, "drives_total": 1, "native_code": True})[0]


def test_the_bench_counts_the_turns_of_each_row():
    sys.path.insert(0, str(ROOT / "bench"))
    spec = importlib.util.spec_from_file_location("_turn_bench", ROOT / "bench" / "turn_bench.py")
    bench = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = bench  # its dataclasses look their module up
    spec.loader.exec_module(bench)
    row = bench._measure("x", "ms", 2, lambda: 1.0)
    assert (row.turns, row.samples) == (3, [1.0, 1.0])
    # The wheel's counters did not move: no turn ran natively.
    assert (row.drives_native, row.drives_total) == (0, 0)
    assert not _bench_gate().scenario_native(row.__dict__)[0]
    assert bench._measure("y", "ms", 2, lambda: 1.0, turns_per_call=0).turns == 0

    class Python:
        def snapshot(self):
            return {}

    assert not bench._native_code(Python(), "snapshot")
    assert bench._native_code({}, "copy")  # a method of a builtin type
    assert not bench._native_code(object(), "snapshot")


def test_the_gate_runs_the_bench_smoke_after_the_upstream_step():
    text = (ROOT / "scripts" / "gate.sh").read_text(encoding="utf-8")
    step = '\nrun bench python3 bench/bench_gate.py --quick --report --json "$LOG_DIR/bench.json"\n'
    assert step in text
    assert text.index("\nrun upstream ") < text.index(step) < text.index('echo "== gate =="')
    workflow = (ROOT / ".github" / "workflows" / "gate.yml").read_text(encoding="utf-8")
    assert "target/gate/bench.log" in workflow and "target/gate/bench.json" in workflow


def test_a_part_is_named_slower_only_beyond_the_noise():
    gate = _bench_gate()
    pin = {"results": [{"name": "a", "median": 0.001}, {"name": "b", "median": 1.0}, {"name": "c", "median": 1.0},
                       {"name": "d", "median": 1.0}]}
    wheel = {"results": [{"name": "a", "median": 0.003}, {"name": "b", "median": 1.5}, {"name": "c", "median": 0.5},
                         {"name": "d", "unavailable": "protocore.x is not built yet"}]}
    states = {c["name"]: c["state"] for c in gate.compare_components(pin, wheel)}
    assert states["a"] == "ok" and states["b"] == "slower than the pin" and states["c"] == "ok"
    assert states["d"].startswith("not built")


def _run_main(monkeypatch, capsys, turn: dict, argv: list[str], tmp_path: Path) -> tuple[int, str]:
    """``bench_gate.main()`` with the children faked: the wheel's turn is ``turn``, the parts are empty."""
    gate = _bench_gate()
    python = tmp_path / "python"
    python.write_text("", encoding="utf-8")

    def child(interpreter, script, args, env, out, log):
        return turn if script == "turn_bench.py" else {"results": []}

    monkeypatch.setattr(gate, "_child", child)
    monkeypatch.setattr(sys, "argv", ["bench_gate.py", "--quick", "--wheel-python", str(python),
                                      "--reference-python", str(python), *argv])
    code = gate.main()
    return code, capsys.readouterr().out


def test_report_mode_prints_every_verdict_and_fails_nothing(monkeypatch, capsys, tmp_path):
    slow = _turn(_numbers(12.0, 9.0, 21.0, (50.0, 90.0)), native_drives=6)
    code, out = _run_main(monkeypatch, capsys, slow, ["--report"], tmp_path)
    assert code == 0
    assert "bench       REPORT (turn miss (" in out and "loop miss (" in out and "snapshot miss (" in out
    assert "memory miss (" in out and "mode        quick, report;" in out
    # The same numbers without --report fail the gate, as before.
    code, out = _run_main(monkeypatch, capsys, slow, [], tmp_path)
    assert code == 1 and "bench       FAIL (missed: turn" in out
    # Not yet native stays RED without --report and is only reported with it.
    python_turn = _turn(_numbers(1.0, 1.0, 1.0, (50.0, 51.0)), native_drives=0)
    code, out = _run_main(monkeypatch, capsys, python_turn, [], tmp_path)
    assert code == 3 and "bench       RED" in out
    code, out = _run_main(monkeypatch, capsys, python_turn, ["--report"], tmp_path)
    assert code == 0 and "turn not yet native" in out


def test_report_mode_still_fails_a_part_that_cannot_run(monkeypatch, capsys, tmp_path):
    gate = _bench_gate()

    def child(*args):
        raise RuntimeError("turn_bench.py exited 1")

    monkeypatch.setattr(gate, "_child", child)
    python = tmp_path / "python"
    python.write_text("", encoding="utf-8")
    monkeypatch.setattr(sys, "argv", ["bench_gate.py", "--quick", "--report", "--wheel-python", str(python),
                                      "--reference-python", str(python)])
    assert gate.main() == 1
    assert "FAIL        turn_bench.py exited 1" in capsys.readouterr().out
