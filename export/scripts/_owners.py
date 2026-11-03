# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Which area owns a file of this repository (``export/owners.d/<area>.toml``).

Every area keeps one fragment::

    area = "<area>"            # the file's name, checked
    role = "what the area does"
    files = ["path/or/glob", ...]
    examples = ["where/its/next/file/goes.rs", ...]   # optional, checked

A pattern is a path relative to the repository root; ``*`` matches within
one path segment, ``**`` any number of segments (none included), ``?`` one
character of a segment. A pattern may name a file that does not exist yet,
so an area adds a new file by adding a pattern to its own fragment.

:func:`overlaps` tells whether two patterns can match one path at all - a
tracked file or not - by walking both patterns at once over every character
that can tell them apart (a product of two automata); that is how the
gate refuses two areas that would both own a future path.
"""
from __future__ import annotations

import re
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
FRAGMENTS = REPO_ROOT / "export" / "owners.d"


def _tokens(pattern: str) -> list[tuple[str, str]]:
    out: list[tuple[str, str]] = []
    i = 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out.append(("segments", ""))  # (?:[^/]+/)*
            i += 3
        elif pattern.startswith("**", i):
            out.append(("any", ""))  # .*
            i += 2
        elif pattern[i] == "*":
            out.append(("star", ""))  # [^/]*
            i += 1
        elif pattern[i] == "?":
            out.append(("one", ""))  # [^/]
            i += 1
        else:
            out.append(("lit", pattern[i]))
            i += 1
    return out


def _regex(pattern: str) -> re.Pattern[str]:
    parts = {"segments": "(?:[^/]+/)*", "any": ".*", "star": "[^/]*", "one": "[^/]"}
    return re.compile("".join(parts[k] if k != "lit" else re.escape(c) for k, c in _tokens(pattern)) + r"\Z")


def _literal_prefix(pattern: str) -> str:
    cut = [i for i in (pattern.find("*"), pattern.find("?")) if i >= 0]
    return pattern[: min(cut)] if cut else pattern


# A state of a pattern's automaton is (token index, inside a segment of a
# ``**/``). ``_closure`` adds what is reached without reading a character.
def _closure(tokens: list[tuple[str, str]], states: set[tuple[int, bool]]) -> frozenset[tuple[int, bool]]:
    stack = list(states)
    seen = set(states)
    while stack:
        i, inside = stack.pop()
        if not inside and i < len(tokens) and tokens[i][0] in ("segments", "any", "star"):
            nxt = (i + 1, False)
            if nxt not in seen:
                seen.add(nxt)
                stack.append(nxt)
    return frozenset(seen)


def _step(tokens: list[tuple[str, str]], states: frozenset, ch: str) -> frozenset:
    out: set[tuple[int, bool]] = set()
    for i, inside in states:
        if inside:  # in a segment of ``**/``: more of it, or its slash
            out.add((i, True) if ch != "/" else (i, False))
            continue
        if i >= len(tokens):
            continue
        kind, lit = tokens[i]
        if kind == "lit" and ch == lit:
            out.add((i + 1, False))
        elif kind == "one" and ch != "/":
            out.add((i + 1, False))
        elif kind == "star" and ch != "/":
            out.add((i, False))
        elif kind == "any":
            out.add((i, False))
        elif kind == "segments" and ch != "/":
            out.add((i, True))
    return _closure(tokens, out)


def overlaps(a: str, b: str) -> bool:
    """Whether some path matches both patterns."""
    pa, pb = _literal_prefix(a), _literal_prefix(b)
    if not (pa.startswith(pb) or pb.startswith(pa)):
        return False
    if pa == a:
        return bool(_regex(b).match(a))
    if pb == b:
        return bool(_regex(a).match(b))
    ta, tb = _tokens(a), _tokens(b)
    # Every character either pattern names, the slash, and one character
    # neither names: nothing else can tell the two automata apart.
    alphabet = sorted({c for k, c in ta + tb if k == "lit"} | {"/", "\x00"})
    start = (_closure(ta, {(0, False)}), _closure(tb, {(0, False)}))
    seen = {start}
    stack = [start]
    while stack:
        sa, sb = stack.pop()
        if (len(ta), False) in sa and (len(tb), False) in sb:
            return True
        for ch in alphabet:
            nxt = (_step(ta, sa, ch), _step(tb, sb, ch))
            if nxt[0] and nxt[1] and nxt not in seen:
                seen.add(nxt)
                stack.append(nxt)
    return False


@dataclass
class Owners:
    areas: dict[str, list[str]]
    roles: dict[str, str]
    examples: dict[str, list[str]]
    _compiled: list[tuple[str, str, re.Pattern[str]]]
    problems: list[str] = field(default_factory=list)  # fragments that do not load as they should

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

    def overlapping(self) -> list[tuple[str, str, str, str]]:
        """Pairs of patterns of two areas that some path matches: (area, pattern, area, pattern)."""
        flat = [(area, pattern) for area, patterns in self.areas.items() for pattern in patterns]
        found = []
        for i, (area_a, a) in enumerate(flat):
            for area_b, b in flat[i + 1:]:
                if area_a != area_b and overlaps(a, b):
                    found.append((area_a, a, area_b, b))
        return found


def load(directory: Path = FRAGMENTS) -> Owners:
    areas: dict[str, list[str]] = {}
    roles: dict[str, str] = {}
    examples: dict[str, list[str]] = {}
    compiled: list[tuple[str, str, re.Pattern[str]]] = []
    problems: list[str] = []
    fragments = sorted(directory.glob("*.toml"))
    if not fragments:
        problems.append(f"no fragments in {directory.relative_to(REPO_ROOT)}")
    for fragment in fragments:
        rel = fragment.relative_to(REPO_ROOT).as_posix()
        try:
            data = tomllib.loads(fragment.read_text(encoding="utf-8"))
        except tomllib.TOMLDecodeError as exc:
            problems.append(f"{rel}: {exc}")
            continue
        area = data.get("area")
        if area != fragment.stem:
            problems.append(f"{rel}: area = {area!r}, not {fragment.stem!r}")
            continue
        files = data.get("files", [])
        if not isinstance(files, list) or not all(isinstance(p, str) and p for p in files):
            problems.append(f"{rel}: files is a list of patterns")
            continue
        areas[area] = list(files)
        roles[area] = data.get("role", "")
        examples[area] = list(data.get("examples", []))
        for pattern in files:
            if pattern.startswith("/") or "\\" in pattern or "/../" in f"/{pattern}/":
                problems.append(f"{rel}: {pattern!r} is not a path relative to the repository root")
            compiled.append((area, pattern, _regex(pattern)))
    return Owners(areas, roles, examples, compiled, problems)
