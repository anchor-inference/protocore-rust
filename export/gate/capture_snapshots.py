#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Record the snapshot payloads the pin's own tests write and read.

Runs the pin's test files that touch snapshots (every file under ``tests/``
of the pinned tree whose text names ``snapshot``) with the reference
interpreter (``target/gate/venv-reference``) and a plugin that records

* ``engine``: what every ``QueryEngine.snapshot()`` returned, and
* ``migrate``: what every ``UpcasterRegistry.upgrade`` of the build's own
  chain (``UPCASTERS``, which ``migrate_snapshot`` reads) was handed,

each with the test node that produced it. Payloads that are not JSON
(``json.dumps`` with ``allow_nan=False`` refuses them) are counted and
skipped; equal payloads (the same JSON text) are kept once. Every ``migrate``
payload is kept. The pin's tests write some three thousand engine snapshots,
most of one shape, so engine snapshots are kept one per shape - the order
of the top-level keys, the kinds and key orders of the history's blocks,
the keys of the run's own state, whether anything is parked, the loop state
and whether tools were discovered - the smallest of each. The corpus goes to
``export/gate/snapshots/corpus.jsonl``, one object per line:
``{"kind", "source", "payload"}``, in the order first seen.

The corpus is an input of the golden ``export/gate/golden_cases/snapshot.py``
and is committed: a recorded engine snapshot carries run ids and clocks, so
recording again gives a different file. ``--check`` reads the committed
corpus and says whether it is well formed (every line parses, kinds known,
payloads mappings, no duplicates).

    python3 export/gate/capture_snapshots.py --write
    python3 export/gate/capture_snapshots.py --check
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "export" / "gate" / "snapshots" / "corpus.jsonl"
REFERENCE_PYTHON = ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"
KINDS = ("engine", "migrate")
# Nodes left out of the recording run: this one counts event-loop steps
# around a snapshot persisted on a worker thread, and the recording's JSON
# encoding of every payload makes the snapshot slower than its four steps.
DESELECTED = (
    "tests/unit/runtime/test_child_retire_order.py::"
    "test_a_drive_cancelled_inside_the_retire_still_left_its_pickup_point",
)

PLUGIN = r'''
import functools
import json
import os

import pytest

_SEEN = set()
_OUT = os.environ["CAPTURE_SNAPSHOTS_OUT"]
_STATE = {"node": "", "skipped": 0}


def _record(kind, payload):
    try:
        text = json.dumps(payload, allow_nan=False)
    except (TypeError, ValueError):
        _STATE["skipped"] += 1
        return
    if text in _SEEN:
        return
    _SEEN.add(text)
    with open(_OUT, "a", encoding="utf-8") as out:
        out.write(json.dumps({"kind": kind, "source": _STATE["node"], "payload": payload},
                             allow_nan=False) + "\n")


def pytest_configure(config):
    from protocore.contracts import snapshot as contract
    from protocore.runtime.query_engine import QueryEngine

    upgrade = contract.UpcasterRegistry.upgrade

    # functools.wraps: the pin's inventory tests read these methods' source,
    # and inspect follows __wrapped__ to it.
    @functools.wraps(upgrade)
    def recording_upgrade(self, snapshot):
        if self is contract.UPCASTERS:
            _record("migrate", snapshot)
        return upgrade(self, snapshot)

    contract.UpcasterRegistry.upgrade = recording_upgrade
    take = QueryEngine.snapshot

    @functools.wraps(take)
    def recording_snapshot(self):
        payload = take(self)
        _record("engine", payload)
        return payload

    QueryEngine.snapshot = recording_snapshot


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_protocol(item, nextitem):
    _STATE["node"] = item.nodeid
    yield


def pytest_sessionfinish(session, exitstatus):
    with open(_OUT + ".skipped", "w", encoding="utf-8") as out:
        out.write(str(_STATE["skipped"]))
'''


def _blocks(payload: dict) -> frozenset:
    found = set()
    history = payload.get("history")
    for message in history if isinstance(history, list) else []:
        if not isinstance(message, dict):
            found.add(("message", type(message).__name__))
            continue
        blocks = message.get("content_blocks")
        if not isinstance(blocks, list):
            found.add(("blocks", type(blocks).__name__))
            continue
        for block in blocks:
            if isinstance(block, dict):
                found.add((str(message.get("role")), tuple(block), str(block.get("kind"))))
            else:
                found.add((str(message.get("role")), type(block).__name__, ""))
    return frozenset(found)


def _shape(payload: dict) -> tuple:
    """What tells two engine snapshots apart for the chain."""
    state = payload.get("run_scoped_state")
    return (
        tuple(payload),
        _blocks(payload),
        tuple(state) if isinstance(state, dict) else type(state).__name__,
        bool(payload.get("pending_interrupts")),
        str(payload.get("state")),
        bool(payload.get("discovered_tools")),
    )


def _reduce(lines: list[str]) -> list[str]:
    """Every migrate payload; the smallest engine snapshot of each shape."""
    kept: dict[object, tuple[int, int, str]] = {}
    for index, line in enumerate(lines):
        row = json.loads(line)
        key = ("migrate", index) if row["kind"] == "migrate" else ("engine", _shape(row["payload"]))
        if key not in kept:
            kept[key] = (index, len(line), line)
        elif len(line) < kept[key][1]:
            kept[key] = (kept[key][0], len(line), line)
    return [line for _, _, line in sorted(kept.values())]


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    import _upstream  # noqa: PLC0415

    return _upstream.pinned_tree()


def _test_files(tree: Path) -> list[str]:
    found = []
    for path in sorted((tree / "tests").rglob("test_*.py")):
        if "snapshot" in path.read_text(encoding="utf-8"):
            found.append(str(path.relative_to(tree)))
    return found


def write(python: Path) -> int:
    tree = _pinned_tree()
    files = _test_files(tree)
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
        plugin_dir = Path(scratch)
        (plugin_dir / "_capture_snapshots_plugin.py").write_text(PLUGIN, encoding="utf-8")
        raw = plugin_dir / "corpus.jsonl"
        env = {
            **os.environ,
            "CAPTURE_SNAPSHOTS_OUT": str(raw),
            "PYTHONPATH": str(plugin_dir),
        }
        run = subprocess.run(
            [str(python), "-m", "pytest", "-q", "-p", "no:cacheprovider", "-p",
             "_capture_snapshots_plugin",
             *(arg for node in DESELECTED for arg in ("--deselect", node)), *files],
            cwd=tree, env=env, check=False, capture_output=True, text=True,
        )
        tail = run.stdout.strip().splitlines()[-1:] if run.stdout.strip() else []
        print(f"pytest on {len(files)} files of the pin: exit {run.returncode} {' '.join(tail)}")
        if run.returncode != 0:
            print(run.stdout[-4000:], run.stderr[-4000:], sep="\n", file=sys.stderr)
            return 1
        recorded = raw.read_text(encoding="utf-8").splitlines() if raw.exists() else []
        lines = _reduce(recorded)
        skipped = (plugin_dir / "corpus.jsonl.skipped").read_text(encoding="utf-8")
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("".join(line + "\n" for line in lines), encoding="utf-8")
    counts = {kind: sum(1 for line in lines if json.loads(line)["kind"] == kind) for kind in KINDS}
    print(f"recorded {len(recorded)} payloads, {skipped} not JSON skipped; wrote "
          f"{OUT.relative_to(ROOT)}: {len(lines)} payloads {counts}")
    return 0


def check() -> int:
    if not OUT.exists():
        print(f"{OUT.relative_to(ROOT)} is missing; record it with --write")
        return 1
    seen: set[str] = set()
    problems = []
    lines = OUT.read_text(encoding="utf-8").splitlines()
    for number, line in enumerate(lines, start=1):
        try:
            row = json.loads(line)
        except ValueError as error:
            problems.append(f"line {number}: {error}")
            continue
        if row.get("kind") not in KINDS or not isinstance(row.get("payload"), dict):
            problems.append(f"line {number}: kind {row.get('kind')!r}, payload a mapping required")
        text = json.dumps(row.get("payload"))
        if text in seen:
            problems.append(f"line {number}: a duplicate payload")
        seen.add(text)
    for problem in problems[:20]:
        print(problem)
    print(f"{OUT.relative_to(ROOT)}: {len(lines)} payloads, {len(problems)} problems")
    return 1 if problems else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    parser.add_argument("--python", type=Path, default=REFERENCE_PYTHON,
                        help="the reference interpreter (default: target/gate/venv-reference)")
    args = parser.parse_args()
    return write(args.python) if args.write else check()


if __name__ == "__main__":
    raise SystemExit(main())
