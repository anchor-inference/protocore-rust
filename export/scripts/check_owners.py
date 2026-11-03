#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Check that every tracked file has exactly one owner (``export/owners.d/<area>.toml``).

    check_owners.py                       # every tracked file: one area, no more, no less;
                                          # no two areas' patterns match a common path;
                                          # every example path is its own area's
    check_owners.py --diff <base>         # the areas whose files changed since <base>
    check_owners.py --diff <base> --area <area>
                                          # ... and fail when a file of another area changed

``--diff`` reads ``git diff --name-only <base>...HEAD`` (the branch's own
changes since it left ``<base>``) plus what is not committed yet, untracked
files included. A deleted file still counts for the area that owned it. The
table itself must hold for the check to say anything, so ``--diff`` runs the
plain check first.

The patterns of two areas must not match one path, whether it is tracked or
not (``_owners.overlaps``): otherwise both areas could add the same new file,
and only a merge would show it. A fragment must own itself, and an area's
``examples`` - the paths its next files are expected at - must be its own.
"""
from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _owners import REPO_ROOT, load  # noqa: E402


def _git(*args: str) -> list[str]:
    out = subprocess.run(["git", "-C", str(REPO_ROOT), *args], capture_output=True, text=True)
    if out.returncode != 0:
        raise SystemExit(f"git {' '.join(args)}: {out.stderr.strip()}")
    return [line for line in out.stdout.splitlines() if line.strip()]


def check_table() -> int:
    owners = load()
    tracked = _git("ls-files")
    problems: list[str] = list(owners.problems)
    per_area: dict[str, int] = {area: 0 for area in owners.areas}
    for path in tracked:
        found = owners.patterns_matching(path)
        areas = sorted({area for area, _ in found})
        if not areas:
            problems.append(f"{path}: no area owns it")
        elif len(areas) > 1:
            problems.append(f"{path}: owned by {len(areas)} areas: " + ", ".join(f"{a} ({p})" for a, p in found))
        else:
            per_area[areas[0]] += 1
    overlapping = owners.overlapping()
    for area_a, a, area_b, b in overlapping:
        problems.append(f"patterns of two areas match a common path: {area_a} {a!r} and {area_b} {b!r}")
    examples = 0
    for area in sorted(owners.areas):
        own = f"export/owners.d/{area}.toml"
        if owners.owners_of(own) != [area]:
            problems.append(f"{own}: owned by {owners.owners_of(own) or 'no area'}, not by {area} itself")
        for path in owners.examples.get(area, []):
            examples += 1
            if owners.owners_of(path) != [area]:
                problems.append(f"example {path} of {area}: owned by {owners.owners_of(path) or 'no area'}")
    for line in problems[:60]:
        print(f"FAIL  {line}")
    if len(problems) > 60:
        print(f"FAIL  ... and {len(problems) - 60} more")
    patterns = sum(len(p) for p in owners.areas.values())
    print("files by area: " + " ".join(f"{a}={n}" for a, n in sorted(per_area.items())))
    if problems:
        print(f"{len(problems)} problems with export/owners.d ({len(tracked)} tracked files, {patterns} patterns)")
        return 1
    print(f"{len(tracked)} tracked files, each owned by exactly one of {len(owners.areas)} areas; "
          f"{patterns} patterns, no two areas' overlap; {examples} examples owned as declared")
    return 0


def check_diff(base: str, area: str | None) -> int:
    owners = load()
    if area is not None and area not in owners.areas:
        raise SystemExit(f"no area {area!r} in export/owners.d")
    changed = set(_git("diff", "--name-only", f"{base}...HEAD"))
    changed |= set(_git("diff", "--name-only", "HEAD"))
    changed |= set(_git("ls-files", "--others", "--exclude-standard"))
    by_area: dict[str, list[str]] = {}
    for path in sorted(changed):
        found = owners.owners_of(path)
        key = found[0] if len(found) == 1 else ("(no owner)" if not found else "(several: " + ",".join(found) + ")")
        by_area.setdefault(key, []).append(path)
    for key in sorted(by_area):
        print(f"{key}: {len(by_area[key])} files")
        for path in by_area[key]:
            print(f"    {path}")
    if not changed:
        print(f"nothing changed since {base}")
    if area is None:
        return 0
    outside = {k: v for k, v in by_area.items() if k != area}
    if outside:
        print(f"FAIL  the change leaves area {area}: " + ", ".join(f"{k} ({len(v)})" for k, v in sorted(outside.items())))
        return 1
    print(f"every changed file is area {area}'s")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--diff", metavar="BASE", help="list the areas whose files changed since BASE")
    parser.add_argument("--area", help="with --diff: fail when a file outside this area changed")
    args = parser.parse_args()
    if args.area and not args.diff:
        parser.error("--area needs --diff")
    status = check_table()
    if args.diff:
        print()
        return check_diff(args.diff, args.area) or status
    return status


if __name__ == "__main__":
    raise SystemExit(main())
