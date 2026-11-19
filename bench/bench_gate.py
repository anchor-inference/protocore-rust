#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The owner's benchmark targets, judged on the wheel; the turn's parts, the wheel against the pin.

    python3 bench/bench_gate.py [--quick] [--report] [--json out.json]
        [--wheel-python target/gate/venv-wheel/bin/python]
        [--reference-python target/gate/venv-reference/bin/python] [--pinned-tree DIR]

The interpreters default to the venvs ``export/scripts/run_upstream_tests.py``
leaves (``scripts/gate.sh`` runs this after it); ``--pinned-tree`` puts the
pin on the reference interpreter's ``PYTHONPATH`` (for a venv that does not
install it). Each part runs in a child with its own interpreter:

1. ``bench/turn_bench.py --impl wheel`` (turn, lag, snapshot, memory): the
   four targets the owner approved, read from ``bench/baseline.json``
   (``targets``), beside the reference's numbers recorded there:
   ``turn`` - the text turn and the turn with a tool call at most
   ``turn_ms_max`` at every history size; ``loop`` - no callback holds the
   loop longer than ``loop_hold_ms_max`` during the turn at 3k;
   ``snapshot`` - a repeated snapshot at 3k within ``snapshot_repeat_ms_max``
   on an interpreter before 3.13; from 3.13 (``snapshot_incremental_gc``:
   the incremental collector, whose one step over the old generation costs
   about 4 ms whatever the call allocated) both the call's own cost, in a
   series with the collector held off around the call only, within
   ``own_ms_max``, and the whole call within ``pin_full_ratio_max`` of the
   pin's on the same interpreter, measured in the same run
   (``turn_bench.py --impl reference --only snapshot``). The verdict line
   carries every figure: the whole call, the call without a collection, the
   collections per call and the pin's time;
   ``memory`` - the anonymous resident memory (``RssAnon`` of
   ``/proc/self/status``) after 20 runs within ``memory_growth_max`` of
   ``RssAnon`` after the history. The total resident set and its file part
   (``RssFile``: the pages of ``_rs.so``, which move with the layout of the
   code in the library) are printed on a ``memory info`` line and judge
   nothing (``bench/baseline.json`` ``config.memory_metric`` says why).
   A target is judged only on scenarios that are native through and
   through, each on its own (``scenario_native``): every turn a scenario
   ran - its warm-up included - moved the runtime's ``drives_native`` and
   ``drives_total`` by one each, and a scenario that runs no turn (the
   snapshot) called the extension's code. A target over a scenario that
   reached a stand-in, ran a turn on the Python loop, or is not native for
   any other reason is ``not yet native`` - never a pass, whatever the
   other scenarios of the run did;
2. ``bench/components.py`` on the reference and on the wheel: the parts of a
   turn one by one, the wheel's median against the pin's (``x`` = wheel /
   pin). A part the wheel has not built is ``not built``. These have no
   approved target: they are listed, a part slower than the pin is named,
   and they do not change the verdict - except the collector's two rows
   (``gc full collect h=3000``, ``gc tracked objects h=3000``), judged as the
   ``collector`` target: the wheel at most ``COLLECTOR_LIMITS`` times the pin.

``--quick`` (the gate's ``bench`` check) uses fewer repeats and drops the
8k history; it stays under a minute while the turn is not native.

``--report`` (the gate's setting while the targets are not met) compares the
numbers with the targets and prints every verdict, but a missed or not yet
native target does not change the exit status: the last line is
``bench  REPORT (...)`` and the exit 0. Only a part that could not run (the
interpreter is missing, the child died) still fails. The gate drops the flag
when the owner's targets are met, and from then on a missed target fails it.

The last block ends with ``bench  PASS`` (every target native and met),
``bench  RED`` (honest: a target is not native yet; nothing measured misses)
or ``bench  FAIL`` (a native target is missed, or a part could not run).
Exit 0 / 3 / 1.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
BASELINE = HERE / "baseline.json"
#: A part of the wheel slower than the pin's by more than this factor and
#: by more than NOISE_MS is named (below it a microsecond part is all noise).
SLOWER = 1.10
NOISE_MS = 0.05

#: The collector rows of ``bench/components.py`` the gate judges against the
#: pin's, with how much worse than the pin each may be. The count of tracked
#: objects is exact; the 5 % takes in what moves between two runs without a
#: change of the code (the facade's lazy tables, caches filled by import
#: order: about 1 % between merges, ``logs`` of the snapshot bench), and is
#: far under what a leak of one object per message of the 3k history adds
#: (3 000 of about 85 000 on the pin, 3.5 %, each a container of more). The
#: time of a full collection follows the objects it walks; two children of
#: the same machine differ by up to about 15 % on a loaded host (the pin's
#: own 8.0-9.1 ms over three runs), so 25 % is noise and more is a cost.
COLLECTOR_LIMITS = {
    "gc full collect h=3000": 1.25,
    "gc tracked objects h=3000": 1.05,
}


def _child(python: str, script: str, args: list[str], env_extra: dict[str, str], out: Path, log: list[str]) -> dict:
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTHON", "VIRTUAL_ENV"))}
    env.update({"PYTHONDONTWRITEBYTECODE": "1", **env_extra})
    started = time.monotonic()
    run = subprocess.run([python, str(HERE / script), *args, "--json", str(out)], capture_output=True, text=True,
                         env=env, cwd=str(ROOT))
    log.append(f"$ {python} bench/{script} {' '.join(args)}  (exit {run.returncode}, "
               f"{time.monotonic() - started:.1f} s)")
    log.extend(run.stdout.splitlines())
    if run.returncode != 0 or not out.exists():
        log.extend(run.stderr.splitlines()[-30:])
        raise RuntimeError(f"bench/{script} on {python} exited {run.returncode}: "
                           f"{(run.stderr.strip().splitlines() or ['no output'])[-1][:200]}")
    return json.loads(out.read_text(encoding="utf-8"))


def _median(results: list[dict], name: str) -> tuple[float | None, str]:
    for row in results:
        if row["name"] == name:
            if row.get("unavailable"):
                return None, row["unavailable"]
            samples = row.get("samples")
            if samples is not None:
                samples = sorted(samples)
                mid = len(samples) // 2
                return (samples[mid] if len(samples) % 2 else (samples[mid - 1] + samples[mid]) / 2), ""
            return row.get("median"), ""
    return None, "not measured"


def scenario_native(row: dict) -> tuple[bool, str]:
    """Whether a row of ``turn_bench.py`` measured native code only, and why not.

    A row that ran turns is native when ``drives_native`` and ``drives_total``
    both moved by exactly its number of turns: one fewer native drive is a
    turn of the Python loop, one more drive of any kind is a turn the row did
    not account for. A row that ran no turn is native when the call it
    measured is the extension's and nothing was driven.
    """
    turns, native, total = row.get("turns") or 0, row.get("drives_native"), row.get("drives_total")
    if native is None or total is None:
        return False, "the runtime's drive counters were not read"
    if turns:
        if native == total == turns:
            return True, ""
        return False, f"{native} native drives, {total} drives in all, for {turns} turns"
    if row.get("native_code") is not True:
        return False, "the measured call is Python code"
    if total:
        return False, f"{total} drives for a row that runs no turn"
    return True, ""


def _python(text: str | None) -> tuple[int, ...]:
    """``"3.14.3"`` as ``(3, 14)``; ``()`` when unknown."""
    try:
        return tuple(int(part) for part in (text or "").split(".")[:2])
    except ValueError:
        return ()


def judge_snapshot(turn: dict, baseline: dict, pin: dict | None) -> dict:
    """The ``snapshot`` verdict: the whole repeated call within the absolute
    target before 3.13; from 3.13 the call without a collection within
    ``own_ms_max`` and the whole call within ``pin_full_ratio_max`` of the
    pin's, measured on the same interpreter in the same run."""
    targets, reference = baseline["targets"], baseline["reference"]["turn_bench"]
    rule = targets["snapshot_incremental_gc"]
    results = turn["results"]
    rows = {row["name"]: row for row in results}
    full_name, own_name = "snapshot repeated h=3000", "snapshot repeated without collection h=3000"
    full, why_full = _median(results, full_name)
    own, why_own = _median(results, own_name)
    collections, _ = _median(results, "snapshot collections per call h=3000")
    python = turn["config"].get("python")
    incremental = _python(python) >= _python(rule["from_python"])
    pin_full, pin_python = None, None
    if pin:
        pin_full, _ = _median(pin["results"], full_name)
        pin_python = pin["config"].get("python")
    shown = [f"repeated {full:.3f} ms" if full is not None else f"repeated unavailable ({why_full})",
             f"without collection {own:.3f} ms" if own is not None else f"without collection unavailable ({why_own})",
             f"{collections:g} collections per call" if collections is not None else "collections not counted",
             f"pin {pin_full:.3f} ms on python {pin_python}" if pin_full is not None else "pin not measured"]
    measured = ", ".join(shown) + f" (python {python})"
    if incremental:
        goal = (f"python >= {rule['from_python']} (incremental collector): without collection <= "
                f"{rule['own_ms_max']} ms and repeated <= x{rule['pin_full_ratio_max']:.3f} the pin's on the "
                f"same interpreter")
    else:
        goal = f"repeated snapshot at 3k <= {targets['snapshot_repeat_ms_max']} ms"
    needed = [full_name] + ([own_name] if incremental else [])
    state = ""
    for name in needed:
        value, _ = _median(results, name)
        if value is None:
            state = "not yet native"
            break
        native, reason = scenario_native(rows[name])
        if not native:
            state = "not yet native"
            measured += f" (not native: {_short(name)}: {reason})"
            break
    if not state and incremental and (pin_full is None or _python(pin_python) != _python(python)):
        state = "not yet native"
        measured += f" (no pin measured on python {python} to compare with)"
    if not state:
        if incremental:
            met = own <= rule["own_ms_max"] and full <= pin_full * rule["pin_full_ratio_max"]
        else:
            met = full <= targets["snapshot_repeat_ms_max"]
        state = "pass" if met else "miss"
    return {"target": "snapshot", "state": state, "measured": measured, "goal": goal,
            "reference": f"repeated {reference.get(full_name, '?')}"}


def judge_targets(turn: dict, baseline: dict, pin: dict | None = None) -> list[dict]:
    """One verdict per approved target: ``pass``, ``miss`` or ``not yet native``;
    ``pin`` is the pin's snapshot run on the reference interpreter."""
    targets, reference = baseline["targets"], baseline["reference"]["turn_bench"]
    results = turn["results"]
    rows = {row["name"]: row for row in results}
    sizes = baseline["config"]["history_sizes"]
    verdicts = []

    def verdict(key: str, names: list[str], check, shown: str, target: str) -> None:
        values, why, python = [], "", ""
        for name in names:
            value, reason = _median(results, name)
            if value is None:
                why = why or f"{name}: {reason}"
            else:
                native, reason = scenario_native(rows[name])
                if not native:
                    python = python or f"{_short(name)}: {reason}"
            values.append(value)
        if why:
            state = "not yet native"
            measured = f"unavailable ({why})"
        elif python:
            state = "not yet native"
            measured = shown.format(*values) + f" (not native: {python})"
        else:
            state = "pass" if check(values) else "miss"
            measured = shown.format(*values)
        ref = ", ".join(f"{_short(n)} {reference.get(n, '?')}" for n in names)
        verdicts.append({"target": key, "state": state, "measured": measured, "goal": target, "reference": ref})

    turn_names = [f"turn text h={s}" for s in sizes] + [f"turn one tool call h={s}" for s in sizes]
    verdict("turn", turn_names, lambda v: max(v) <= targets["turn_ms_max"],
            " ".join(f"{_short(n)}={{:.3f}}" for n in turn_names) + " ms",
            f"<= {targets['turn_ms_max']} ms at every history size (constant, not O(n))")
    verdict("loop", ["loop hold max h=3000"], lambda v: v[0] <= targets["loop_hold_ms_max"],
            "hold max {:.3f} ms", f"no callback holds the loop > {targets['loop_hold_ms_max']} ms during a turn at 3k")
    verdicts.append(judge_snapshot(turn, baseline, pin))
    grow = targets["memory_growth_max"]
    # The anonymous part of the resident set (RssAnon): what the turn allocates. The total and the file
    # part (pages of _rs.so) move with the layout of the code in the library, so they are reported
    # (``memory_info``) and judge nothing.
    verdict("memory", ["rss anon after history h=3000", "rss anon after 20 turns h=3000"],
            lambda v: abs(v[1] / v[0] - 1) <= grow,
            "{:.1f} MiB anonymous after the history, {:.1f} MiB after 20 runs",
            f"anonymous memory (RssAnon) after 20 runs within +-{grow:.0%} of RssAnon after the history")
    return verdicts


def memory_info(turn: dict) -> str | None:
    """One line with the memory figures that judge nothing: file part and total, and the judged one beside them."""
    results = turn["results"]
    cells = []
    for label, tag in (("anon (judged)", "anon "), ("file", "file "), ("total", "")):
        a, _ = _median(results, f"rss {tag}after history h=3000")
        b, _ = _median(results, f"rss {tag}after 20 turns h=3000")
        if a is None or b is None:
            return None
        cells.append(f"{label} {a:.1f} -> {b:.1f} MiB ({b / a - 1:+.1%})")
    return "; ".join(cells)


def _short(name: str) -> str:
    return (name.replace("turn one tool call ", "tool ").replace("turn text ", "text ")
            .replace("rss anon after ", "anon ").replace("rss after ", "rss "))


def compare_components(reference: dict, wheel: dict) -> list[dict]:
    pin = {r["name"]: r for r in reference["results"]}
    rows = []
    for row in wheel["results"]:
        ref = pin.get(row["name"], {})
        entry = {"name": row["name"], "pin_ms": ref.get("median"), "wheel_ms": row.get("median")}
        if row.get("unavailable"):
            entry["state"] = f"not built ({row['unavailable'][:80]})"
        elif ref.get("median") in (None, 0):
            entry["state"] = f"pin unavailable ({ref.get('unavailable', 'not measured')[:80]})"
        else:
            entry["ratio"] = row["median"] / ref["median"]
            slower = entry["ratio"] > SLOWER and row["median"] - ref["median"] > NOISE_MS
            entry["state"] = "slower than the pin" if slower else "ok"
        rows.append(entry)
    return rows


def judge_collector(reference: dict, wheel: dict) -> list[dict]:
    """The ``collector`` verdict: each row of ``COLLECTOR_LIMITS`` on the wheel
    at most its limit times the pin's. ``not yet native`` where either side
    has no number for a row."""
    pin = {r["name"]: r for r in reference["results"]}
    ours = {r["name"]: r for r in wheel["results"]}
    measured, goal, ref, state = [], [], [], "pass"
    for name, limit in COLLECTOR_LIMITS.items():
        theirs, mine = pin.get(name, {}).get("median"), ours.get(name, {}).get("median")
        goal.append(f"{_short(name)} <= x{limit:.2f} pin")
        if not theirs or mine is None:
            measured.append(f"{_short(name)}=not measured")
            state = "not yet native" if state == "pass" else state
            continue
        ratio = mine / theirs
        measured.append(f"{_short(name)}={mine:.3f} (x{ratio:.2f})")
        ref.append(f"{_short(name)}={theirs:.3f}")
        if ratio > limit:
            state = "miss"
    return [{"target": "collector", "state": state, "measured": " ".join(measured), "goal": "; ".join(goal),
             "reference": " ".join(ref) or "not measured"}]


def _summary(verdicts: list[dict]) -> str:
    """``turn miss: text h=0=3.5 ...; loop pass`` - one short clause per target for the gate's line."""
    if not verdicts:
        return "no target judged"
    parts = []
    for v in verdicts:
        clause = f"{v['target']} {v['state']}"
        if v["state"] != "pass":
            clause += f" ({v['measured']})"
        parts.append(clause)
    return "; ".join(parts)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--quick", action="store_true", help="the gate's smoke: fewer repeats, no 8k history")
    parser.add_argument("--report", action="store_true",
                        help="print the verdicts against the targets, but a miss or a target not yet native does "
                             "not change the exit status")
    parser.add_argument("--wheel-python", default=str(ROOT / "target" / "gate" / "venv-wheel" / "bin" / "python"))
    parser.add_argument("--reference-python",
                        default=str(ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"))
    parser.add_argument("--pinned-tree", help="put this checkout of the pin on the reference's PYTHONPATH")
    parser.add_argument("--json", help="write the verdicts and every number here")
    args = parser.parse_args()
    started = time.monotonic()
    baseline = json.loads(BASELINE.read_text(encoding="utf-8"))
    log: list[str] = []
    problems: list[str] = []
    ref_env = {"PYTHONPATH": args.pinned_tree} if args.pinned_tree else {}
    repeat = "2" if args.quick else "5"
    turn = reference_parts = wheel_parts = pin_snapshot = None
    for python in (args.wheel_python, args.reference_python):
        if not Path(python).exists():
            problems.append(f"{python} does not exist (scripts/gate.sh's upstream step makes it)")
    with tempfile.TemporaryDirectory(prefix="bench-gate-") as tmp:
        if not problems:
            try:
                turn = _child(args.wheel_python, "turn_bench.py",
                              ["--impl", "wheel", "--lane", "native", "--repeat", repeat,
                               "--only", "turn", "--only", "lag", "--only", "snapshot", "--only", "memory"],
                              {}, Path(tmp) / "turn.json", log)
            except RuntimeError as exc:
                problems.append(str(exc))
            try:
                # The pin's snapshot on the reference interpreter, in the same run: from 3.13 the
                # wheel's snapshot is judged against it.
                pin_snapshot = _child(args.reference_python, "turn_bench.py",
                                      ["--impl", "reference", "--repeat", repeat, "--only", "snapshot"],
                                      ref_env, Path(tmp) / "snapshot-reference.json", log)
            except RuntimeError as exc:
                problems.append(str(exc))
            parts = ["--repeat", "3" if args.quick else "7", *(["--quick"] if args.quick else [])]
            try:
                # The reference first: it writes the snapshot payload the wheel reads.
                reference_parts = _child(args.reference_python, "components.py", parts, ref_env,
                                         Path(tmp) / "components-reference.json", log)
                wheel_parts = _child(args.wheel_python, "components.py", parts, {},
                                     Path(tmp) / "components-wheel.json", log)
            except RuntimeError as exc:
                problems.append(str(exc))
    for line in log:
        print(line)
    verdicts = judge_targets(turn, baseline, pin_snapshot) if turn else []
    components = compare_components(reference_parts, wheel_parts) if reference_parts and wheel_parts else []
    if reference_parts and wheel_parts:
        verdicts += judge_collector(reference_parts, wheel_parts)

    print("\n== bench ==")
    print(f"mode        {'quick' if args.quick else 'full'}{', report' if args.report else ''}; targets from bench/baseline.json "
          f"(approved {baseline['targets']['approved']}); reference = pin {baseline['config']['pin'][:12]}")
    if turn:
        print(f"wheel       native_drives={turn['config'].get('native_drives')} "
              f"python={turn['config'].get('python')}")
    for v in verdicts:
        print(f"target      {v['target']:<9} {v['state'].upper():<15} {v['measured']}")
        print(f"            {'':<9} goal: {v['goal']}; a26: {v['reference']}")
    info = memory_info(turn) if turn else None
    if info:
        print(f"memory info {info} - only the anonymous figure is judged")
    for c in components:
        if "ratio" in c:
            shown = f"pin {c['pin_ms']:9.3f} ms  wheel {c['wheel_ms']:9.3f} ms  x{c['ratio']:.2f}"
        elif c["pin_ms"] is not None:
            shown = f"pin {c['pin_ms']:9.3f} ms"
        else:
            shown = ""
        print(f"component   {c['name']:<34} {shown:<50} {c['state']}")
    for line in problems:
        print(f"FAIL        {line}")
    missed = [v["target"] for v in verdicts if v["state"] == "miss"]
    waiting = [v["target"] for v in verdicts if v["state"] == "not yet native"]
    slower = [c["name"] for c in components if c["state"] == "slower than the pin"]
    if slower:
        print(f"note        slower than the pin (no approved target, verdict unchanged): {', '.join(slower)}")
    print(f"elapsed     {time.monotonic() - started:.1f} s")
    if args.json:
        Path(args.json).write_text(json.dumps({"targets": verdicts, "components": components, "problems": problems,
                                               "turn": turn, "pin_snapshot": pin_snapshot,
                                               "reference_parts": reference_parts,
                                               "wheel_parts": wheel_parts}, indent=1), encoding="utf-8")
    if args.report and not problems:
        print(f"bench       REPORT ({_summary(verdicts)})")
        return 0
    if problems or missed:
        print(f"bench       FAIL ({'; '.join(problems + [f'missed: {m}' for m in missed])[:200]})")
        return 1
    if waiting:
        print(f"bench       RED (honest: not yet native: {', '.join(waiting)})")
        return 3
    print("bench       PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
