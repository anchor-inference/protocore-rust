#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Show community commits not yet absorbed into this checkout's pin.

Prints the pin, HEAD of the sibling community checkout, and `git log`
between them. Classify each commit by the SOURCE_MAP kinds of the files
it touches so a replay knows whether it is a catalog regeneration, a
Python-shim copy, or a native translation.
"""
from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
UPSTREAM_FILE = REPO_ROOT / "export" / "UPSTREAM"
SOURCE_MAP = REPO_ROOT / "export" / "SOURCE_MAP.toml"
DEFAULT_COMMUNITY = REPO_ROOT.parent / "protocore-community"


def read_pin() -> str:
    text = UPSTREAM_FILE.read_text(encoding="utf-8")
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("commit="):
            return line.split("=", 1)[1].strip()
    raise SystemExit(f"no commit= in {UPSTREAM_FILE}")


def load_kinds() -> dict[str, str]:
    kinds: dict[str, str] = {}
    src: str | None = None
    for line in SOURCE_MAP.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line.startswith("src = "):
            src = line.split("=", 1)[1].strip().strip('"')
        elif line.startswith("kind = ") and src is not None:
            kinds[src] = line.split("=", 1)[1].strip().strip('"')
            src = None
    return kinds


def git(repo: Path, *args: str) -> str:
    return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()


def classify(paths: list[str], kinds: dict[str, str]) -> set[str]:
    found: set[str] = set()
    for path in paths:
        if path in kinds:
            found.add(kinds[path])
            continue
        # docs / tests / repo meta are not in the native map
        if path.startswith("tests/"):
            found.add("community-test")
        elif path.startswith("docs/") or path.endswith(".md"):
            found.add("docs")
        else:
            found.add("unmapped")
    return found


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--community", type=Path, default=DEFAULT_COMMUNITY)
    args = parser.parse_args(argv)
    community = args.community.resolve()
    pin = read_pin()
    head = git(community, "rev-parse", "HEAD")
    print(f"pin     {pin}")
    print(f"head    {head}")
    if pin == head:
        print("status  in-sync")
        return 0
    print("status  behind")
    print()
    kinds = load_kinds() if SOURCE_MAP.is_file() else {}
    log = git(
        community,
        "log",
        "--reverse",
        "--name-only",
        "--pretty=format:COMMIT %H %s",
        f"{pin}..{head}",
    )
    if not log:
        print("no commits in range (pin not an ancestor?)")
        return 1
    current_subject = ""
    current_hash = ""
    paths: list[str] = []

    def flush() -> None:
        if not current_hash:
            return
        tags = ",".join(sorted(classify(paths, kinds))) or "empty"
        print(f"{current_hash[:12]}  [{tags}]  {current_subject}")
        for path in paths:
            kind = kinds.get(path, "unmapped")
            print(f"            {kind:16} {path}")

    for line in log.splitlines():
        if line.startswith("COMMIT "):
            flush()
            rest = line[len("COMMIT ") :]
            current_hash, _, current_subject = rest.partition(" ")
            paths = []
        elif line.strip():
            paths.append(line.strip())
    flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
