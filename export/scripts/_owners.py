# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Which area owns a file of this repository (``export/OWNERS.toml``).

A pattern is a path relative to the repository root; ``*`` matches within
one path segment, ``**`` any number of segments (none included), ``?`` one
character of a segment.
"""
from __future__ import annotations

import re
import tomllib
from dataclasses import dataclass
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
OWNERS = REPO_ROOT / "export" / "OWNERS.toml"


def _regex(pattern: str) -> re.Pattern[str]:
    out = []
    i = 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out.append("(?:[^/]+/)*")
            i += 3
        elif pattern.startswith("**", i):
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    return re.compile("".join(out) + r"\Z")


@dataclass
class Owners:
    areas: dict[str, list[str]]
    roles: dict[str, str]
    _compiled: list[tuple[str, str, re.Pattern[str]]]

    def owners_of(self, path: str) -> list[str]:
        """Every area with a pattern that matches ``path`` (one, when the table holds)."""
        found: list[str] = []
        for area, _, regex in self._compiled:
            if regex.match(path) and area not in found:
                found.append(area)
        return found

    def owner_of(self, path: str) -> str | None:
        """The one area that owns ``path``; None when none or several do."""
        found = self.owners_of(path)
        return found[0] if len(found) == 1 else None

    def patterns_matching(self, path: str) -> list[tuple[str, str]]:
        return [(area, pattern) for area, pattern, regex in self._compiled if regex.match(path)]


def load(path: Path = OWNERS) -> Owners:
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    areas: dict[str, list[str]] = {}
    roles: dict[str, str] = {}
    compiled: list[tuple[str, str, re.Pattern[str]]] = []
    for area, spec in data.get("areas", {}).items():
        areas[area] = list(spec.get("files", []))
        roles[area] = spec.get("role", "")
        for pattern in areas[area]:
            compiled.append((area, pattern, _regex(pattern)))
    return Owners(areas, roles, compiled)
