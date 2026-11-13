#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Shards of the wheel run: which test files run in which process, and how the
summaries of the processes become the summary of one run.

``run_upstream_tests.py`` runs the pinned suite on the wheel in several pytest
processes, each over a share of the test files and each in a virtual
environment of its own (the child hook's pointer file and report directory
belong to a venv). ``export/gate/shards.toml`` says how many, which files run
alone afterwards (they assert a wall-clock budget) and which files stay in one
shard (they share state across files). The share of a file is a matter of
cost only - the plugin records every node's duration, the next run balances by
it - never of the verdict: ``merge`` gives the summary a single run would have
written, and the gate's comparison of a sharded run with an unsharded one is
node by node (``GATE_SHARDS=1`` runs in one process).

    _gate_shards.py --check      # shards.toml names files the pinned suite has
"""
from __future__ import annotations

import os
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
CONFIG = REPO_ROOT / "export" / "gate" / "shards.toml"

#: Seconds a file costs before its nodes run (the interpreter has imported its
#: module, its fixtures are set up): the cost of a file with no recorded time.
FILE_OVERHEAD = 0.05
#: A node with no recorded duration costs this much.
NODE_DEFAULT = 0.02
#: Fewer files than this per shard and the run stays in one process: the start
#: of a pytest process and of a venv costs more than the run saves.
MIN_FILES_PER_SHARD = 12


def load_config() -> dict:
    data = tomllib.loads(CONFIG.read_text(encoding="utf-8"))
    return {"shards": int(data.get("shards", 1)), "quiet": list(data.get("quiet", [])),
            "together": [list(group) for group in data.get("together", [])],
            "binding_quiet": list(data.get("binding_quiet", []))}


def shard_count(config: dict) -> int:
    """How many shards: ``GATE_SHARDS`` (1 = one process), else the config's."""
    raw = os.environ.get("GATE_SHARDS")
    if raw:
        if not raw.isdigit() or int(raw) < 1:
            raise SystemExit(f"GATE_SHARDS={raw!r} is not a number of shards (1 or more)")
        return int(raw)
    return max(1, config["shards"])


def plan(files: list[str], cost: dict[str, float], config: dict, shards: int) -> tuple[list[list[str]], list[str]]:
    """The files of each shard, and the files that run alone afterwards.

    Longest first onto the lightest shard (a file of ``together`` moves as one
    unit); inside a shard the files keep the order they have in ``files``.
    With one shard, or too few files to split, everything is one share in
    ``files`` order and nothing runs apart (a run that is one process is the
    old run).
    """
    order = {f: i for i, f in enumerate(files)}
    if shards <= 1 or len(files) < MIN_FILES_PER_SHARD * shards:
        return [list(files)], []
    quiet = [f for f in files if f in set(config["quiet"])]
    rest = [f for f in files if f not in set(quiet)]
    units: list[list[str]] = []
    placed: set[str] = set()
    for group in config["together"]:
        members = [f for f in group if f in order and f not in set(quiet)]
        if members:
            units.append(members)
            placed.update(members)
    units += [[f] for f in rest if f not in placed]

    def weight(unit: list[str]) -> float:
        return sum(cost.get(f, 0.0) + FILE_OVERHEAD for f in unit)

    loads = [0.0] * shards
    shares: list[list[str]] = [[] for _ in range(shards)]
    for unit in sorted(units, key=lambda u: (-weight(u), order[u[0]])):
        k = min(range(shards), key=lambda i: (loads[i], i))
        shares[k] += unit
        loads[k] += weight(unit)
    return [sorted(share, key=order.__getitem__) for share in shares], quiet


def file_costs(files: list[str], collected: list[str], durations: dict[str, float]) -> dict[str, float]:
    """Seconds per file: the recorded durations of its nodes, a default for a node with none."""
    cost = {f: 0.0 for f in files}
    for nodeid in collected:
        path = nodeid.split("::", 1)[0]
        if path in cost:
            cost[path] += durations.get(nodeid, NODE_DEFAULT)
    return cost


def partition_problems(files: list[str], shares: list[list[str]], quiet: list[str]) -> list[str]:
    """What is wrong with a plan: a file in no share, or in two."""
    placed = [f for share in shares for f in share] + list(quiet)
    seen: dict[str, int] = {}
    for f in placed:
        seen[f] = seen.get(f, 0) + 1
    twice = sorted(f for f, n in seen.items() if n > 1)
    lost = sorted(set(files) - set(seen))
    stray = sorted(set(seen) - set(files))
    return ([f"{len(lost)} test files in no shard: {', '.join(lost[:3])}"] if lost else []) \
        + ([f"{len(twice)} test files in more than one shard: {', '.join(twice[:3])}"] if twice else []) \
        + ([f"{len(stray)} files in a shard that are not the run's: {', '.join(stray[:3])}"] if stray else [])


def duplicated(collected: list[str]) -> list[str]:
    """The nodes the shards between them collected more than once."""
    seen: set[str] = set()
    twice: set[str] = set()
    for nodeid in collected:
        (twice if nodeid in seen else seen).add(nodeid)
    return sorted(twice)


def report_problems(report: dict, missing: int) -> list[str]:
    """What the run of the shards says is wrong with how the nodes were shared out.

    ``report`` is what ``run_upstream_tests._run_on_wheel`` leaves in the
    summary (``shard_report``): the plan's own faults and the nodes that ran
    in more than one process; ``missing`` is how many reference nodes no
    process accounted for.
    """
    problems = list(report.get("partition", []))
    if report.get("duplicates"):
        problems.append(f"{len(report['duplicates'])} nodes ran in more than one shard: "
                        f"{', '.join(report['duplicates'][:3])}")
    if missing:
        problems.append(f"{missing} reference nodes ran in no shard")
    return problems


_LIST_KEYS = ("collected", "touched_stub", "passed_touching_stub", "parametrized_by_stand_in")
_DICT_KEYS = ("outcomes", "collection_errors", "source_reads", "params", "stub_reasons", "stub_names",
              "failure_text", "spawned_python", "collect_taint", "raw", "turns", "trace", "timed_out",
              "reference_source_reads", "durations")


def merge(parts: list[dict]) -> dict:
    """One summary from the summaries of the shards (and the run kept apart).

    Lists are joined, maps are merged, a problem every shard reports is one
    problem, the fixtures a shard found tainted are the union by name, and
    the stand-ins a swap replaced are counted by name over the shards (a shard
    has imported only the modules of its files).
    """
    first = parts[0]
    merged = dict(first)
    for key in _LIST_KEYS:
        merged[key] = [item for part in parts for item in part.get(key, [])]
    for key in _DICT_KEYS:
        if any(key in part for part in parts):
            merged[key] = {k: v for part in parts for k, v in part.get(key, {}).items()}
    merged["problems"] = list(dict.fromkeys(line for part in parts for line in part.get("problems", [])))
    taint: dict[str, object] = {}
    for part in parts:
        for label, why in part.get("fixture_taint", []):
            taint.setdefault(label, why)
    merged["fixture_taint"] = sorted(taint.items())
    if any(part.get("swapped") for part in parts):
        names = sorted({name for part in parts for name in (part.get("swapped") or {}).get("names", [])})
        swapped = dict(next(part["swapped"] for part in parts if part.get("swapped")))
        swapped["names"] = names
        swapped["replaced"] = len(names)
        merged["swapped"] = swapped
    merged["unbuilt_hits"] = sum(part.get("unbuilt_hits", 0) for part in parts)
    merged["status"] = max(part.get("status", 0) for part in parts)
    merged["exitstatus"] = max(part.get("exitstatus", 0) for part in parts)
    return merged


def main() -> int:
    import argparse

    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--check", action="store_true", required=True)
    parser.parse_args()
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from _upstream import pinned_tree  # noqa: PLC0415

    config = load_config()
    root = pinned_tree()
    files = {p.relative_to(root).as_posix() for p in (root / "tests").rglob("test_*.py")}
    named = [*config["quiet"], *(f for group in config["together"] for f in group)]
    problems = [f"{f} is not a test file of the pinned suite" for f in named if f not in files]
    seen: dict[str, int] = {}
    for i, group in enumerate(config["together"]):
        for f in group:
            if f in seen:
                problems.append(f"{f} is in two groups of `together`")
            seen[f] = i
    overlap = sorted(set(config["quiet"]) & set(seen))
    problems += [f"{f} is both quiet and in a group of `together`" for f in overlap]
    problems += [f"{f} is not a file of crates/protocore-py/tests" for f in config["binding_quiet"]
                 if not (REPO_ROOT / "crates" / "protocore-py" / "tests" / f).is_file()]
    if config["shards"] < 1:
        problems.append("shards is below 1")
    for line in problems:
        print(f"FAIL {line}")
    if problems:
        return 1
    print(f"ok    {CONFIG.relative_to(REPO_ROOT)}: {config['shards']} shards, {len(config['quiet'])} quiet files, "
          f"{len(config['together'])} groups, {len(config['binding_quiet'])} binding files alone, every file exists")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
