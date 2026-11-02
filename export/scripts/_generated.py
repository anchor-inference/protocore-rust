# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The ``--check`` every generator shares: is the committed file what it renders?"""
from __future__ import annotations

import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]


def check_generated(dest: Path, text: str, regenerate: str) -> int:
    """0 when ``dest`` holds exactly ``text``; otherwise name the first difference.

    The file is compared byte for byte with what the generator renders now, so
    a hand edit of generated output and a source that has moved on since the
    last ``--write`` both fail the same way.
    """
    rel = dest.relative_to(REPO_ROOT) if dest.is_relative_to(REPO_ROOT) else dest
    current = dest.read_text(encoding="utf-8") if dest.exists() else None
    if current == text:
        print(f"ok    {rel} is what the generator renders", file=sys.stderr)
        return 0
    if current is None:
        print(f"FAIL  {rel} does not exist", file=sys.stderr)
    else:
        was = current.splitlines()
        now = text.splitlines()
        for index, (before, after) in enumerate(zip(was, now), start=1):
            if before != after:
                print(
                    f"FAIL  {rel}:{index} reads {before[:120]!r}, "
                    f"the generator renders {after[:120]!r}",
                    file=sys.stderr,
                )
                break
        else:
            print(
                f"FAIL  {rel} has {len(was)} lines, the generator renders {len(now)}",
                file=sys.stderr,
            )
    print(f"run: {regenerate}", file=sys.stderr)
    return 1
