#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Show upstream commits not yet absorbed into this checkout's pin.

Prints the pin, HEAD of the upstream checkout named in export/UPSTREAM, and
`git log` between them. Classify each commit by the SOURCE_MAP kinds of the
files it touches so a replay knows whether it is a catalog regeneration, a
Python-shim copy, or a native translation. Renames are detected (`-M`), so a
moved file shows as `R old -> new` with the kind of its mapped source rather
than as an unmapped addition plus a silent deletion.
"""
from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _upstream import _git_env, pin as read_pin, upstream_checkout  # noqa: E402
SOURCE_MAP = REPO_ROOT / "export" / "SOURCE_MAP.toml"
DEFAULT_UPSTREAM_ROOT = upstream_checkout()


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
    return subprocess.check_output(
        ["git", *args], cwd=repo, text=True, env=_git_env()
    ).strip()


def classify(paths: list[str], kinds: dict[str, str]) -> set[str]:
    found: set[str] = set()
    for path in paths:
        if path in kinds:
            found.add(kinds[path])
            continue
        # docs / tests / repo meta are not in the native map
        if path.startswith("tests/"):
            found.add("upstream-test")
        elif path.startswith("docs/") or path.endswith(".md"):
            found.add("docs")
        else:
            found.add("unmapped")
    return found


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upstream", type=Path, default=DEFAULT_UPSTREAM_ROOT)
    args = parser.parse_args(argv)
    upstream = args.upstream.resolve()
    pin = read_pin()
    head = git(upstream, "rev-parse", "HEAD")
    print(f"pin     {pin}")
    print(f"head    {head}")
    if pin == head:
        print("status  in-sync")
        return 0
    print("status  behind")
    print()
    kinds = load_kinds() if SOURCE_MAP.is_file() else {}
    log = git(
        upstream,
        "log",
        "--reverse",
        "--name-status",
        "-M",
        "--pretty=format:COMMIT %H %s",
        f"{pin}..{head}",
    )
    if not log:
        print("no commits in range (pin not an ancestor?)")
        return 1
    current_subject = ""
    current_hash = ""
    paths: list[str] = []
    changes: list[tuple[str, str, str]] = []

    def flush() -> None:
        if not current_hash:
            return
        tags = ",".join(sorted(classify(paths, kinds))) or "empty"
        print(f"{current_hash[:12]}  [{tags}]  {current_subject}")
        for status, old, new in changes:
            # A renamed file keeps the mapping of the source it came from.
            kind = kinds.get(new) or kinds.get(old, "unmapped")
            shown = f"{old} -> {new}" if old != new else new
            print(f"            {status:5} {kind:16} {shown}")

    for line in log.splitlines():
        if line.startswith("COMMIT "):
            flush()
            rest = line[len("COMMIT ") :]
            current_hash, _, current_subject = rest.partition(" ")
            paths = []
            changes = []
        elif line.strip():
            fields = line.strip().split("\t")
            status = fields[0]
            old = fields[1]
            new = fields[-1]
            changes.append((status, old, new))
            # The kind of a rename is the kind of the mapped source it renames.
            paths.append(old if status.startswith(("R", "D")) else new)
    flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
