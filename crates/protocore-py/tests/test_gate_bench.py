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


def _turn(values: dict[str, float | str], native_drives: int | None) -> dict:
    results = []
    for name, value in values.items():
        row = {"name": name, "samples": [value]} if not isinstance(value, str) else {"name": name, "unavailable": value}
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


def test_the_gate_runs_the_bench_smoke_after_the_upstream_step():
    text = (ROOT / "scripts" / "gate.sh").read_text(encoding="utf-8")
    step = '\nrun bench python3 bench/bench_gate.py --quick --json "$LOG_DIR/bench.json"\n'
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
