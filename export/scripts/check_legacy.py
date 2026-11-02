#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Check that legacy-a3/INVENTORY.md lists exactly the files left in legacy-a3/src.

Each crate keeps the sources of the previous translation that are not ported
yet in ``crates/<crate>/legacy-a3/src/`` and one table row per file in
``crates/<crate>/legacy-a3/INVENTORY.md``. A file without a row has no owner;
a row without a file was ported and its row not removed. Prints, per crate,
the files left and how many have no counterpart at the pin (``a3-only``).
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
ROW = re.compile(r"^\| `([^`]+)` \| ([^|]+) \|")


def main() -> int:
    problems: list[str] = []
    summary: list[str] = []
    for legacy in sorted(REPO_ROOT.glob("crates/*/legacy-a3")):
        crate = legacy.parent.name
        files = {p.relative_to(legacy / "src").as_posix() for p in (legacy / "src").rglob("*") if p.is_file()}
        inventory = legacy / "INVENTORY.md"
        rows: dict[str, str] = {}
        for line in inventory.read_text(encoding="utf-8").splitlines() if inventory.exists() else []:
            match = ROW.match(line)
            if match:
                rows[match.group(1)] = match.group(2).strip()
        problems += [f"{crate}: legacy-a3/src/{f} has no row in INVENTORY.md" for f in sorted(files - set(rows))]
        problems += [f"{crate}: INVENTORY.md lists {f}, which legacy-a3/src does not have" for f in sorted(set(rows) - files)]
        a3_only = sum(1 for f in files if rows.get(f, "").startswith("a3-only"))
        summary.append(f"{crate} {len(files)} files ({a3_only} a3-only)")
    for line in problems:
        print(f"FAIL  {line}")
    print("legacy-a3: " + "; ".join(summary) + ("" if not problems else f"; {len(problems)} problems"))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
