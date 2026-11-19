#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Record ``bench/baseline.json``: the reference's numbers at the pin and the owner's targets.

    taskset -c 2-5 python3 bench/record_baseline.py --reference-python <venv>/bin/python \\
        [--pinned-tree DIR]

Runs ``bench/turn_bench.py --impl reference`` (every scenario, ``--repeat``
5) and ``bench/components.py`` (``--repeat`` 7, histories up to 8k) on the
reference interpreter, and writes the medians with the configuration they
were measured in (interpreter, CPU affinity and governor, the pin, the
command) and the targets ``bench/bench_gate.py`` judges the wheel by.
"""
from __future__ import annotations

import argparse
import datetime
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
import bench_gate  # noqa: E402
import turn_bench  # noqa: E402

#: The owner's targets (approved 2026-11-03).
TARGETS = {
    "approved": "2026-11-03",
    "turn_ms_max": 5.0,
    "loop_hold_ms_max": 2.0,
    "snapshot_repeat_ms_max": 5.0,
    "memory_growth_max": 0.10,
    # Approved 2026-11-19: the repeated snapshot under the incremental collector (3.13 and later).
    "snapshot_incremental_gc": {
        "approved": "2026-11-19",
        "from_python": "3.13",
        "own_ms_max": 5.0,
        "pin_full_ratio_max": 0.3333,
        "why": (
            'From 3.13 the collector is incremental: a call that allocates more than 2000 containers starts a'
            ' collection inside itself, and one step of it over the old generation costs about 4 ms whatever '
            'the call allocated (3.14.3, h=3000: 2100 empty dicts start the same one collection, 3.9 ms; the '
            "snapshot's 18036 containers, every one of them part of what the pin returns, 6 ms). The wheel's "
            "own cost is held to the old figure and the whole call to a third of the pin's on the same "
            'interpreter (pin 27-30 ms, wheel 7.8-8.6 ms on 3.14.3).'
        ),
    },
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--reference-python", required=True)
    parser.add_argument("--pinned-tree")
    parser.add_argument("--out", default=str(HERE / "baseline.json"))
    args = parser.parse_args()
    env = {"PYTHONPATH": args.pinned_tree} if args.pinned_tree else {}
    log: list[str] = []
    with tempfile.TemporaryDirectory(prefix="bench-baseline-") as tmp:
        turn = bench_gate._child(args.reference_python, "turn_bench.py", ["--impl", "reference", "--repeat", "5"],
                                 env, Path(tmp) / "turn.json", log)
        parts = bench_gate._child(args.reference_python, "components.py", ["--repeat", "7"], env,
                                  Path(tmp) / "components.json", log)
    print("\n".join(log))
    pin = subprocess.run(["git", "-C", str(ROOT), "show", "-s", "--format=%H", "HEAD"], capture_output=True,
                         text=True).stdout.strip()
    upstream = dict(line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
                    if "=" in line and not line.startswith("#"))
    turn_medians = {}
    for row in turn["results"]:
        value, why = bench_gate._median([row], row["name"])
        turn_medians[row["name"]] = round(value, 3) if value is not None else f"unavailable: {why}"
    part_medians = {row["name"]: round(row["median"], 3) if "median" in row else f"unavailable: {row['unavailable']}"
                    for row in parts["results"]}
    # What the memory target judges and why is written by hand, with the numbers that justify it: keep it.
    out_path = Path(args.out)
    kept = json.loads(out_path.read_text(encoding="utf-8")).get("config", {}).get("memory_metric") \
        if out_path.exists() else None
    baseline = {
        "config": {
            "pin": upstream["commit"].strip(),
            "recorded_from": pin,
            "recorded": datetime.date.today().isoformat(),
            "command": "taskset -c 2-5 python3 bench/record_baseline.py --reference-python <reference venv python>",
            "turn_bench": {k: v for k, v in turn["config"].items() if k not in ("protocore",)},
            "components": parts["config"],
            "history_sizes": list(turn_bench.HISTORY_SIZES),
            "memory_turns": turn_bench.MEMORY_TURNS,
            "affinity": sorted(os.sched_getaffinity(0)),
            "unit": "milliseconds unless the name says otherwise (rss: MiB; snapshot json: bytes; async for: events/s)",
            **({"memory_metric": kept} if kept else {}),
        },
        "targets": TARGETS,
        "reference": {"turn_bench": turn_medians, "components": part_medians},
    }
    Path(args.out).write_text(json.dumps(baseline, indent=1) + "\n", encoding="utf-8")
    print(f"wrote {Path(args.out).relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
