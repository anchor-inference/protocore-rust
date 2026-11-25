#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Check that the lock rule of clippy.toml cannot be switched off quietly.

* ``crates/protocore-py/clippy.toml`` (clippy reads it instead of the
  workspace's for the binding) carries every entry of ``clippy.toml``;
* ``clippy::disallowed_methods`` is allowed (``allow``/``expect``, item or
  crate level) only where the rule is implemented: the native lock, the GIL
  entry and the token of a GIL already held (both in ``rt/gil.rs``), and
  the two serializers of ``serde_json`` the writers of JSON text make
  (``json_utils/marker.rs``, which write an integer past 64 bits as its
  number). Anywhere else it would take a lock or write a marker past the
  rule.
"""
from __future__ import annotations

import re
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
ALLOWED_AT = {
    "crates/protocore/src/exec/lock.rs": 1,
    "crates/protocore/src/json_utils/marker.rs": 2,
    "crates/protocore-py/src/rt/gil.rs": 2,
}
ATTRIBUTE = re.compile(r"#!?\[\s*(?:allow|expect)\s*\([^\]]*disallowed_methods")


def main() -> int:
    problems: list[str] = []
    workspace = tomllib.loads((REPO_ROOT / "clippy.toml").read_text(encoding="utf-8"))["disallowed-methods"]
    binding = tomllib.loads((REPO_ROOT / "crates/protocore-py/clippy.toml").read_text(encoding="utf-8"))["disallowed-methods"]
    have = {entry["path"] for entry in binding}
    for entry in workspace:
        if entry["path"] not in have:
            problems.append(f"crates/protocore-py/clippy.toml lacks {entry['path']} of clippy.toml")
    found: dict[str, int] = {}
    for file in sorted(REPO_ROOT.glob("crates/*/src/**/*.rs")):
        count = len(ATTRIBUTE.findall(file.read_text(encoding="utf-8")))
        if count:
            found[file.relative_to(REPO_ROOT).as_posix()] = count
    if found != ALLOWED_AT:
        for path in sorted(set(found) | set(ALLOWED_AT)):
            if found.get(path, 0) != ALLOWED_AT.get(path, 0):
                problems.append(f"{path}: disallowed_methods allowed {found.get(path, 0)} times, expected {ALLOWED_AT.get(path, 0)}")
    for line in problems:
        print(f"FAIL  {line}")
    if problems:
        return 1
    print(f"lock lint: {len(workspace)} denied methods ({len(binding)} in the binding), "
          f"allowed only in {', '.join(sorted(ALLOWED_AT))}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
