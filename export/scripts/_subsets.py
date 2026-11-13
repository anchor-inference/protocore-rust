#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The gate's per-area fragments, merged.

``export/gate/subsets.d/<area>.toml`` names the upstream test files whose
results answer for an area, and optionally in ``waits_on`` the other areas
whose stand-ins its nodes may still run into (an area that declares it is
DONE only when every stub node of its subset waits for one of them); ``native_exceptions.d/<area>.toml`` and ``log_messages.d/<area>.toml`` carry
the area's native exceptions and the log records its tests assert on. An
exception entry has ``tests``, ``reason``, ``native_substitute`` and
``expect``: the text of the assertion its nodes fail with on the wheel, which
the run looks for in the failure; a node that fails with other text is not
excused. Each area edits its own fragments only.

Merging refuses: a fragment whose ``area`` is not its file name, a test file
in two fragments, a test file of the pin in none, a listed file the pin does
not have, and a node id excepted twice.

    _subsets.py --check   # merge, print the coverage, fail on any of the above
"""
from __future__ import annotations

import argparse
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
GATE = REPO_ROOT / "export" / "gate"


@dataclass(frozen=True)
class Subsets:
    owner: dict[str, str]  # test file (relative to the upstream root) -> area
    areas: list[str]
    exceptions: dict[str, tuple[str, str, str, str]]  # node id -> (area, reason, substitute, expect)
    log_messages: list[dict]
    waits_on: dict[str, list[str] | None]  # area -> the areas its subset may wait for (None: not declared)


def _fragments(kind: str) -> list[tuple[str, dict]]:
    out = []
    for path in sorted((GATE / kind).glob("*.toml")):
        data = tomllib.loads(path.read_text(encoding="utf-8"))
        if data.get("area") != path.stem:
            raise SystemExit(f"{path.relative_to(REPO_ROOT)}: area = {data.get('area')!r}, not {path.stem!r}")
        out.append((path.stem, data))
    return out


def pin_test_files(upstream: Path) -> set[str]:
    return {p.relative_to(upstream).as_posix() for p in (upstream / "tests").rglob("test_*.py")}


def load(upstream: Path | None = None) -> Subsets:
    owner: dict[str, str] = {}
    problems: list[str] = []
    areas: list[str] = []
    waits_on: dict[str, list[str] | None] = {}
    for area, data in _fragments("subsets.d"):
        areas.append(area)
        waits_on[area] = list(data["waits_on"]) if "waits_on" in data else None
        for rel in data.get("files", []):
            if rel in owner:
                problems.append(f"{rel} is in both {owner[rel]} and {area}")
            owner[rel] = area
    exceptions: dict[str, tuple[str, str, str, str]] = {}
    for area, data in _fragments("native_exceptions.d"):
        for entry in data.get("exceptions", []):
            tests = entry.get("tests") or []
            if not tests:
                problems.append(f"native_exceptions.d/{area}.toml: an entry without tests (whole files are not excepted)")
            reason, substitute = entry.get("reason", ""), entry.get("native_substitute", "")
            if not reason or not substitute:
                problems.append(f"native_exceptions.d/{area}.toml: {tests} needs reason and native_substitute")
            expect = entry.get("expect", "")
            if not isinstance(expect, str) or not expect.strip():
                problems.append(f"native_exceptions.d/{area}.toml: {tests} needs expect, the text of the assertion "
                                "that fails on the wheel (a node that fails for another reason is not excused)")
            for node in tests:
                if node in exceptions:
                    problems.append(f"{node} is excepted by both {exceptions[node][0]} and {area}")
                exceptions[node] = (area, reason, substitute, expect)
    messages: list[dict] = []
    for area, data in _fragments("log_messages.d"):
        messages.extend({**entry, "area": area} for entry in data.get("messages", []))
    for area, waited in waits_on.items():
        if waited is None:
            continue
        problems += [f"subsets.d/{area}.toml: waits_on names {other!r}, which is no area or the area itself"
                     for other in waited if other not in areas or other == area]
    if upstream is not None:
        present = pin_test_files(upstream)
        problems += [f"{rel} is a test file of the pin in no fragment" for rel in sorted(present - set(owner))]
        problems += [f"{rel} is listed but the pin has no such file" for rel in sorted(set(owner) - present)]
    if problems:
        for line in problems:
            print(f"FAIL  {line}", file=sys.stderr)
        raise SystemExit(f"the gate fragments do not merge: {len(problems)} problems")
    return Subsets(owner, areas, exceptions, messages, waits_on)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--check", action="store_true", required=True)
    parser.parse_args()
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from _upstream import pinned_tree

    upstream = pinned_tree()
    subsets = load(upstream)
    total = len(pin_test_files(upstream))
    print(
        f"subsets: {len(subsets.owner)}/{total} test files in {len(subsets.areas)} areas, no file twice; "
        f"native exceptions {len(subsets.exceptions)}; log messages {len(subsets.log_messages)}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
