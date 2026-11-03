#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Check that the tree is laid out the way export/SOURCE_MAP.toml says.

For every file of the pin the map names:

* the facade file (``py``) exists;
* the crate file of a translated module (``rust``) exists - for a module the
  crate splits into a directory (``runtime/query/``), the directory does;
* package data the crate carries (a template, the retrieval lexicon: kind
  ``asset`` with a ``rust`` path) is the pin's file byte for byte, because the
  crate embeds its own copy and nothing else would notice it drift.

    check_layout.py [--upstream TREE]

Exit code is non-zero when anything does not hold.
"""
from __future__ import annotations

import argparse
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _upstream import pinned_tree  # noqa: E402

SOURCE_MAP = REPO_ROOT / "export" / "SOURCE_MAP.toml"


def problems(root: Path) -> tuple[list[str], dict[str, int]]:
    found: list[str] = []
    counts = {"files": 0, "rust": 0, "copies": 0}
    for entry in tomllib.loads(SOURCE_MAP.read_text(encoding="utf-8"))["files"]:
        counts["files"] += 1
        src = entry["src"]
        if not (root / src).is_file():
            found.append(f"{src}: in the map, not in the pin")
            continue
        py = entry.get("py")
        if py and not (REPO_ROOT / py).is_file():
            found.append(f"{src}: facade file {py} is missing")
        rust = entry.get("rust")
        if not rust:
            continue
        counts["rust"] += 1
        target = REPO_ROOT / rust
        if rust.endswith("/"):
            if not target.is_dir():
                found.append(f"{src}: crate directory {rust} is missing")
            continue
        if not target.is_file():
            found.append(f"{src}: crate file {rust} is missing")
            continue
        if entry.get("kind") == "asset":
            counts["copies"] += 1
            if target.read_bytes() != (root / src).read_bytes():
                found.append(f"{src}: the crate's copy {rust} differs from the pin")
    return found, counts


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--upstream", type=Path, default=None,
                        help="the pinned tree to read (default: export/scripts/_upstream.pinned_tree())")
    args = parser.parse_args()
    root = args.upstream.resolve() if args.upstream else pinned_tree()
    found, counts = problems(root)
    for line in found:
        print(f"FAIL  {line}")
    print(f"layout: {counts['files']} files of the map, {counts['rust']} with a crate path, "
          f"{counts['copies']} crate copies of package data compared byte for byte; {len(found)} problems")
    return 1 if found else 0


if __name__ == "__main__":
    raise SystemExit(main())
