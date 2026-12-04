# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The benchmark gate: a target passes only on a native turn that meets it."""
from __future__ import annotations

import gc
import importlib.util
import json
import mmap
import os
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]


def _bench_gate():
    sys.path.insert(0, str(ROOT / "bench"))
    spec = importlib.util.spec_from_file_location("_bench_gate", ROOT / "bench" / "bench_gate.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _turn_bench():
    sys.path.insert(0, str(ROOT / "bench"))
    spec = importlib.util.spec_from_file_location("_turn_bench_for_tests", ROOT / "bench" / "turn_bench.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module  # its dataclasses look their module up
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
    # ``rss`` is the anonymous memory, the figure the target judges; the total and the file part are reported
    # with figures that would fail a target if they were judged.
    out.update({"loop hold max h=3000": hold_ms, "snapshot repeated h=3000": snap_ms,
                "rss anon after history h=3000": rss[0], "rss anon after 20 turns h=3000": rss[1],
                "rss file after history h=3000": 30.0, "rss file after 20 turns h=3000": 60.0,
                "rss after history h=3000": rss[0] + 30.0, "rss after 20 turns h=3000": rss[1] + 60.0})
    return out


def _states(turn: dict) -> dict[str, str]:
    return {v["target"]: v["state"] for v in _bench_gate().judge_targets(turn, _baseline())}


def test_the_baseline_holds_the_owners_targets_and_the_reference_numbers():
    baseline = _baseline()
    incremental = baseline["targets"]["snapshot_incremental_gc"]
    assert {k: v for k, v in baseline["targets"].items() if k != "snapshot_incremental_gc"} == {
        "approved": "2026-11-03", "turn_ms_max": 5.0, "loop_hold_ms_max": 2.0,
        "snapshot_repeat_ms_max": 5.0, "memory_growth_max": 0.1}
    assert {k: v for k, v in incremental.items() if k != "why"} == {
        "approved": "2026-11-19", "from_python": "3.13", "own_ms_max": 5.0, "pin_full_ratio_max": 0.3333}
    reference = baseline["reference"]["turn_bench"]
    for name in ("turn text h=0", "turn text h=1000", "turn text h=3000", "loop hold max h=3000",
                 "snapshot repeated h=3000", "rss after history h=3000", "rss after 20 turns h=3000",
                 "rss anon after history h=3000", "rss anon after 20 turns h=3000",
                 "rss file after history h=3000", "rss file after 20 turns h=3000"):
        assert isinstance(reference[name], float), name
    metric = baseline["config"]["memory_metric"]
    assert "RssAnon" in metric["judged"] and metric["changed"] == "2026-11-13"
    assert metric["null_experiment"]["with_170kb_unused_code"]["anon_growth_pct"] == pytest.approx(
        metric["null_experiment"]["without_probe"]["anon_growth_pct"], abs=0.05)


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


def test_a_sample_starts_after_a_full_collection_outside_its_timing(monkeypatch):
    bench = _turn_bench()
    events: list[str] = []
    monkeypatch.setattr(bench.gc, "collect", lambda *a: events.append("collect") or 0)

    def once() -> float:
        events.append("call")
        return 1.0

    bench._measure("x", "ms", 3, once)
    # The warm-up and every sample: the collector is emptied before each call, never inside one.
    assert events == ["collect", "call"] * 4


def _components():
    sys.path.insert(0, str(ROOT / "bench"))
    spec = importlib.util.spec_from_file_location("_components_for_tests", ROOT / "bench" / "components.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def test_the_collector_rows_time_full_collections_over_a_live_history(monkeypatch):
    components = _components()
    monkeypatch.setattr(components, "SNAPSHOT_HISTORY", 40)
    real_collect = components.gc.collect
    collected: list[int] = []
    alive: list[int] = []

    def collect(*args):
        collected.append(1)
        return real_collect(*args)

    built = components._history

    def history(n):
        made = built(n)
        alive.append(len(made))
        return made

    monkeypatch.setattr(components.gc, "collect", collect)
    monkeypatch.setattr(components, "_history", history)
    timed, tracked = components._collector_rows(3)
    assert alive == [40]
    # One collection before the count, then the warm-up and three timed ones.
    assert len(collected) == 1 + 1 + 3
    assert timed["name"] == "gc full collect h=40" and timed["unit"] == "ms" and timed["n"] == 3
    assert 0 < timed["median"] <= timed["p95"]
    assert tracked["name"] == "gc tracked objects h=40" and tracked["unit"] == "objects"
    assert tracked["median"] == tracked["p95"] > 40 and tracked["n"] == 1


def test_the_collector_measure_times_the_call_and_reports_what_stops_it():
    components = _components()
    calls: list[int] = []
    row = components._measure("x", 4, lambda: calls.append(1))
    assert len(calls) == 5 and row["n"] == 4 and row["median"] >= 0 and row["p95"] >= row["median"]

    def broken():
        raise RuntimeError("down")

    assert "down" in components._measure("y", 2, broken)["unavailable"]


def _collector_parts(collect: float, tracked: float) -> dict:
    return {"results": [{"name": "gc full collect h=3000", "median": collect},
                        {"name": "gc tracked objects h=3000", "median": tracked}]}


@pytest.mark.parametrize(("collect", "tracked", "state"), [
    (4.0, 60_000.0, "pass"),      # the wheel well under the pin
    (10.0, 85_000.0, "pass"),     # within the noise of a full collection
    (10.5, 85_000.0, "miss"),     # beyond it
    (8.0, 89_000.0, "pass"),      # a count within its 5 %
    (8.0, 89_500.0, "miss"),      # a count beyond it
])
def test_the_collector_target_holds_the_wheel_to_the_pin(collect: float, tracked: float, state: str):
    gate = _bench_gate()
    (verdict,) = gate.judge_collector(_collector_parts(8.0, 85_000.0), _collector_parts(collect, tracked))
    assert verdict["target"] == "collector" and verdict["state"] == state, verdict


def test_a_collector_row_missing_on_either_side_is_not_a_pass():
    gate = _bench_gate()
    wheel = {"results": [{"name": "gc full collect h=3000", "unavailable": "x"}]}
    (verdict,) = gate.judge_collector(_collector_parts(8.0, 85_000.0), wheel)
    assert verdict["state"] == "not yet native"


def test_the_gate_runs_the_bench_smoke_after_the_upstream_step():
    text = (ROOT / "scripts" / "gate.sh").read_text(encoding="utf-8")
    step = '\nrun bench python3 bench/bench_gate.py --quick --report --json "$LOG_DIR/bench.json"\n'
    assert step in text
    assert text.index("\nrun upstream ") < text.index(step) < text.index('echo "== gate =="')
    workflow = (ROOT / ".github" / "workflows" / "gate.yml").read_text(encoding="utf-8")
    # The self-hosted job's target/ is its trust class's (scripts/gate_container.sh names it GATE_CI_TARGET).
    assert "$GATE_CI_TARGET/gate/bench.log" in workflow and "GATE_CI_TARGET }}/gate/bench.json" in workflow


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


# --- the memory target judges anonymous memory -------------------------------

STATUS = "Name:\tpython\nVmRSS:\t  90000 kB\nRssAnon:\t   46000 kB\nRssFile:\t   34000 kB\nRssShmem:\t       0 kB\n"


@pytest.mark.skipif(not Path("/proc/self/statm").exists(), reason="the bench reads Linux /proc")
def test_the_memory_figure_is_rssanon_of_proc_status(tmp_path):
    bench = _turn_bench()
    status = tmp_path / "status"
    status.write_text(STATUS, encoding="ascii")
    fields = bench.memory_fields(str(status))
    assert fields["anon"] == 46000 * 1024 and fields["file"] == 34000 * 1024
    # Not the total resident set, not VmRSS: RssAnon alone is what the target judges.
    assert fields["anon"] not in (fields["rss"], 90000 * 1024)


def _hold_freed_pages() -> bytearray:
    """Leave the allocator's heap holding about 100 MiB that was touched and freed: chunks below the mmap
    threshold, freed behind a chunk that stays, so the heap is not trimmed and keeps the pages resident. A
    malloc of 64 MiB is then served from them, and the process's anonymous memory does not grow by it -
    the state a process is in after a few thousand tests. Returns the chunk that keeps them, to hold."""
    chunks = [bytearray(100 * 1024) for _ in range(1000)]
    keep = bytearray(100 * 1024)
    del chunks
    return keep


@pytest.mark.skipif(not os.path.exists("/proc/self/status"), reason="needs Linux")
@pytest.mark.parametrize("heap", ["as-it-is", "holding-freed-pages"])
def test_on_linux_the_figure_is_what_this_process_holds_in_anonymous_pages(heap):
    bench = _turn_bench()
    keep = _hold_freed_pages() if heap == "holding-freed-pages" else None
    before = bench.memory_fields()
    # Pages new to the process, whatever its allocator holds: a private anonymous mapping, each page touched.
    ballast = mmap.mmap(-1, 64 * 2**20, flags=mmap.MAP_PRIVATE, prot=mmap.PROT_READ | mmap.PROT_WRITE)
    for offset in range(0, len(ballast), mmap.PAGESIZE):
        ballast[offset] = 1
    after = bench.memory_fields()
    assert after["anon"] - before["anon"] >= 60 * 2**20
    ballast.close()
    del keep


@pytest.mark.parametrize("text, complaint", [
    ("Name:\tpython\nVmRSS:\t 90000 kB\nRssFile:\t 34000 kB\n", "no RssAnon line"),
    ("Name:\tpython\nRssAnon:\t 46000 kB\n", "no RssFile line"),
    ("RssAnon:\t lots kB\nRssFile:\t 1 kB\n", "RssAnon is not"),
    ("", "no RssAnon line"),
])
def test_a_kernel_without_the_field_is_a_loud_refusal_not_a_zero(tmp_path, text, complaint):
    bench = _turn_bench()
    status = tmp_path / "status"
    status.write_text(text, encoding="ascii")
    with pytest.raises(bench.MemoryUnavailable, match=complaint):
        bench.memory_fields(str(status))


def test_where_there_is_no_proc_status_the_figure_refuses(tmp_path):
    bench = _turn_bench()
    with pytest.raises(bench.MemoryUnavailable, match="cannot read"):
        bench.memory_fields(str(tmp_path / "no-such-status"))


def test_the_target_judges_the_anonymous_rows_and_not_the_total_or_the_file_part():
    # Anonymous +4.9 % passes though the total grew 70 %; anonymous +11 % misses though the total grew 1 %.
    assert _states(_turn(_numbers(1.0, 1.0, 1.0, (100.0, 104.9)), 3))["memory"] == "pass"
    assert _states(_turn(_numbers(1.0, 1.0, 1.0, (100.0, 111.0)), 3))["memory"] == "miss"
    numbers = _numbers(1.0, 1.0, 1.0, (100.0, 104.0))
    numbers["rss after 20 turns h=3000"] = numbers["rss after history h=3000"] * 0.5
    assert _states(_turn(numbers, 3))["memory"] == "pass"


def test_a_run_that_cannot_read_anonymous_memory_never_passes_the_target():
    numbers = _numbers(1.0, 1.0, 1.0, (100.0, 104.0))
    why = "MemoryUnavailable: /proc/self/status has no RssAnon line (needs Linux 4.5 or later)"
    numbers["rss anon after history h=3000"] = why
    numbers["rss anon after 20 turns h=3000"] = why
    verdict = {v["target"]: v for v in _bench_gate().judge_targets(_turn(numbers, 3), _baseline())}["memory"]
    assert verdict["state"] == "not yet native" and "MemoryUnavailable" in verdict["measured"]
    # A turn with no anonymous rows at all (an old turn_bench) says "not measured", not a pass.
    old = {k: v for k, v in _numbers(1.0, 1.0, 1.0, (100.0, 104.0)).items() if "anon" not in k}
    assert _states(_turn(old, 3))["memory"] == "not yet native"


def test_the_report_names_the_file_part_and_the_total_beside_the_judged_figure():
    line = _bench_gate().memory_info(_turn(_numbers(1.0, 1.0, 1.0, (100.0, 104.0)), 3))
    assert line == ("anon (judged) 100.0 -> 104.0 MiB (+4.0%); file 30.0 -> 60.0 MiB (+100.0%); "
                    "total 130.0 -> 164.0 MiB (+26.2%)")


def _snapshot_run(python: str, full: float, own: float, collections: float = 1.0) -> dict:
    turn = _turn(_numbers(1.0, 1.0, full, (100, 101)) | {
        "snapshot repeated without collection h=3000": own,
        "snapshot collections per call h=3000": collections}, 3)
    turn["config"]["python"] = python
    return turn


def _pin_snapshot(python: str, full: float) -> dict:
    return {"config": {"python": python}, "results": [{"name": "snapshot repeated h=3000", "samples": [full]}]}


def _snapshot_verdict(turn: dict, pin: dict | None) -> dict:
    (verdict,) = [v for v in _bench_gate().judge_targets(turn, _baseline(), pin) if v["target"] == "snapshot"]
    return verdict


@pytest.mark.parametrize(("full", "state"), [(4.9, "pass"), (5.1, "miss")])
def test_before_313_the_snapshot_is_held_to_the_absolute_target(full: float, state: str):
    # The pin, however slow, changes nothing before the incremental collector.
    verdict = _snapshot_verdict(_snapshot_run("3.12.13", full, 1.0), _pin_snapshot("3.12.13", 100.0))
    assert verdict["state"] == state


@pytest.mark.parametrize(("full", "own", "pin", "state"), [
    (8.0, 2.5, 30.0, "pass"),
    (10.1, 2.5, 30.0, "miss"),   # over a third of the pin's whole call
    (8.0, 5.1, 30.0, "miss"),    # the call's own cost over the old figure
    (4.0, 4.0, 9.0, "miss"),     # within 5 ms, yet not a third of a fast pin
])
def test_from_313_the_snapshot_is_held_to_its_own_cost_and_to_a_third_of_the_pins(
        full: float, own: float, pin: float, state: str):
    verdict = _snapshot_verdict(_snapshot_run("3.14.3", full, own), _pin_snapshot("3.14.3", pin))
    assert verdict["state"] == state


def test_the_snapshot_verdict_shows_every_figure():
    verdict = _snapshot_verdict(_snapshot_run("3.14.3", 8.0, 2.5, 1.0), _pin_snapshot("3.14.3", 30.0))
    assert verdict["measured"] == ("repeated 8.000 ms, without collection 2.500 ms, 1 collections per call, "
                                   "pin 30.000 ms on python 3.14.3 (python 3.14.3)")
    old = _snapshot_verdict(_snapshot_run("3.12.13", 3.0, 2.5, 1.0), None)
    assert "without collection 2.500 ms" in old["measured"] and "pin not measured" in old["measured"]


@pytest.mark.parametrize("pin", [None, _pin_snapshot("3.12.13", 30.0)])
def test_from_313_a_snapshot_without_a_pin_on_the_same_interpreter_is_not_a_pass(pin):
    verdict = _snapshot_verdict(_snapshot_run("3.14.3", 1.0, 1.0), pin)
    assert verdict["state"] == "not yet native"
    assert "no pin measured on python 3.14.3" in verdict["measured"]


def test_the_snapshot_rows_count_collections_and_hold_the_collector_off_in_a_series_of_their_own(monkeypatch):
    bench = _turn_bench()
    seen: list[bool] = []

    class Engine:
        def snapshot(self):
            seen.append(gc.isenabled())
            if gc.isenabled():
                gc.collect()  # one collection inside the call
            return {}

    monkeypatch.setattr(bench, "_engine", lambda api, history: (Engine(), None))
    monkeypatch.setattr(bench, "_native_code", lambda obj, name: True)
    assert gc.isenabled()
    rows = {row.name: row for row in bench.scenario_snapshot({}, 3)}
    assert gc.isenabled()
    assert rows["snapshot collections per call h=3000"].samples == [1.0, 1.0, 1.0]
    assert len(rows["snapshot repeated without collection h=3000"].samples) == 3
    # first: warm-up + 3; repeated: warm-up + 3, collector on; without collection: warm-up + 3, off.
    assert seen == [True] * 8 + [False] * 4


def test_a_wheel_without_its_native_twins_is_refused_by_the_native_lane(monkeypatch):
    # The native lane's targets judge the turn on the extension's twins of
    # the adapters: a wheel that lacks them is a loud refusal, not a silent
    # turn over the pin's Python doubles.
    import builtins

    turn_bench = _turn_bench()
    real_import = builtins.__import__

    def without_twins(name, *args, **kwargs):
        if name == "protocore._rs._testing":
            raise ImportError("no twins in this wheel")
        return real_import(name, *args, **kwargs)

    monkeypatch.delitem(sys.modules, "protocore._rs._testing", raising=False)
    monkeypatch.setattr(builtins, "__import__", without_twins)
    with pytest.raises(RuntimeError, match="native twins"):
        turn_bench.adapters("native")
    import protocore.tests_support.adapters as python

    assert turn_bench.adapters("compat") is python


def test_the_components_measure_a_turn_with_the_queues_held_as_the_hosts_lists(monkeypatch):
    sys.path.insert(0, str(ROOT / "bench"))
    spec = importlib.util.spec_from_file_location("_components_for_tests", ROOT / "bench" / "components.py")
    components = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(components)
    monkeypatch.setattr(components, "QUEUE_SIZES", (10,))
    assigned: list = []
    made = components.turn_bench._engine

    def engine(api, size, tools=None):
        e, llm = made(api, size, tools)
        assigned.append(e)
        return e, llm

    monkeypatch.setattr(components.turn_bench, "_engine", engine)
    rows = components._queue_rows(1)
    assert [r["name"] for r in rows] == ["turn text h=10 live queues", "turn one tool call h=10 live queues"]
    assert all("unavailable" not in r and r["median"] > 0 for r in rows), rows
    assert assigned and all(type(e._steer_queue) is list and type(e._follow_up_queue) is list for e in assigned)
