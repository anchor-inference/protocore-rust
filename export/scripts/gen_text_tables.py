#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Write the character tables the native text analysis reads Python's ``str`` through.

Tool retrieval tokenises with ``str.casefold``, ``str.isalpha``,
``str.islower``, ``str.istitle``, ``str.isupper``, ``str.split``,
``str.strip`` and the ``\\w``, ``\\d`` and ``\\s`` classes of ``re``. Each of
them is defined by the Unicode database of the interpreter, which is not the
one Rust's standard library carries, and the interpreters of the gate do not
share one (CPython 3.12 reads Unicode 15.0, 3.13 15.1, 3.14 16.0). The crate
answers as the interpreter it runs under, so it carries the tables of every
interpreter of ``reference_env.toml`` (the reference and its ``matrix``):
``crates/protocore/src/runtime/text_analysis/tables.rs``, written by this
script:

    python3 export/scripts/gen_text_tables.py           # write
    python3 export/scripts/gen_text_tables.py --check   # compare

Each interpreter is asked for its own answers (``--dump``, in an interpreter
with the gate's lock, see ``_gate_golden.python_for``). A table is written
once: what every interpreter answers alike (``common``) and, per interpreter,
only what it answers beyond that (``only``), so three Unicode versions cost
little more than one.
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
import tomllib
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "crates" / "protocore" / "src" / "runtime" / "text_analysis" / "tables.rs"
REFERENCE_ENV = ROOT / "export" / "gate" / "reference_env.toml"

_WORD = re.compile(r"\w")
_DIGIT = re.compile(r"\d")
_SPACE = re.compile(r"\s")

#: The range tables: name, doc, the predicate of one character.
RANGE_TABLES = [
    ("WORD", "`re`'s `\\w` on `str`.", lambda c: _WORD.match(c) is not None),
    ("DIGIT", "`re`'s `\\d` on `str`.", lambda c: _DIGIT.match(c) is not None),
    ("SPACE", "`re`'s `\\s`, which is also what `str.split()` and `str.strip()` cut at.",
     lambda c: _SPACE.match(c) is not None),
    ("ALPHA", "`str.isalpha` of one character.", str.isalpha),
    ("LOWER", "`Py_UNICODE_ISLOWER`: `c.islower()` of one character.", str.islower),
    ("UPPER", "`Py_UNICODE_ISUPPER`: `c.isupper()` of one character.", str.isupper),
    ("TITLE", "`Py_UNICODE_ISTITLE`: `c.istitle()` of one character that is neither lower nor upper.",
     lambda c: c.istitle() and not c.isupper() and not c.islower()),
    ("STR_DIGIT", "`str.isdigit` of one character (`str.isdecimal` is `re`'s `\\d`).", str.isdigit),
    ("NUMERIC", "`str.isnumeric` of one character.", str.isnumeric),
    ("PRINTABLE", "`str.isprintable` of one character.", str.isprintable),
    ("SIGMA_CASED", "A character `str.lower` reads as cased beside a capital sigma, where it is not\n"
                    "/// case-ignorable: `(c + 'Σ').lower()` ends in a final sigma.",
     lambda c: (c + "\u03a3").lower()[-1] == "\u03c2"),
    ("SIGMA_IGNORABLE", "A case-ignorable character, which `str.lower` skips looking for the cased\n"
                        "/// neighbours of a capital sigma: `('A' + c + 'Σ').lower()` ends in a final sigma\n"
                        "/// where `(c + 'Σ').lower()` does not.",
     lambda c: ("A" + c + "\u03a3").lower()[-1] == "\u03c2" and (c + "\u03a3").lower()[-1] != "\u03c2"),
]
MAP_TABLES = [
    ("FOLD", "`c.casefold()` for every character it changes, by code point."),
    ("LOWER_MAP", "`c.lower()` for every character it changes, by code point (a capital sigma\n"
                  "/// alone: its final form depends on its neighbours)."),
    ("UPPER_MAP", "`c.upper()` for every character it changes, by code point."),
    ("TITLE_MAP", "`c.title()` for every character where it is not `c.upper()`, by code point."),
    ("CASE", "What `c`, a literal of an IGNORECASE pattern of `re`, matches (`c` among them), for every\n"
             "/// character that matches more than itself, by code point."),
]


def _codes():
    return (code for code in range(sys.maxunicode + 1) if not 0xD800 <= code <= 0xDFFF)


def _ranges(test) -> list[tuple[int, int]]:
    ranges: list[tuple[int, int]] = []
    start = None
    for code in range(sys.maxunicode + 2):
        inside = code <= sys.maxunicode and not 0xD800 <= code <= 0xDFFF and test(chr(code))
        if inside and start is None:
            start = code
        elif not inside and start is not None:
            ranges.append((start, code - 1))
            start = None
    return ranges


def _case_sets() -> list[tuple[int, str]]:
    """What a literal character of an IGNORECASE pattern matches, where it is more than itself.

    ``re`` folds through its own tables (``_sre.unicode_tolower`` and the extra
    cases of ``re._casefix``), which are neither Unicode's simple case folding
    nor ``str.casefold``: every character those relate is a candidate, and the
    interpreter says which of them ``re.fullmatch(re.escape(c), x, re.I)`` takes.
    """
    import _sre  # noqa: PLC0415

    related: dict[int, set[int]] = {}

    def relate(a: int, b: int) -> None:
        related.setdefault(a, set()).add(b)
        related.setdefault(b, set()).add(a)

    for code in _codes():
        char = chr(code)
        relate(code, _sre.unicode_tolower(code))
        for other in (char.lower(), char.upper(), char.casefold(), char.title()):
            if len(other) == 1:
                relate(code, ord(other))
    sets = []
    for code in sorted(related):
        group, todo = set(), [code]
        while todo:
            item = todo.pop()
            if item not in group:
                group.add(item)
                todo.extend(related.get(item, ()))
        if len(group) < 2:
            continue
        literal = re.compile(re.escape(chr(code)), re.IGNORECASE)
        matched = sorted(item for item in group if literal.fullmatch(chr(item)))
        if len(matched) > 1:
            sets.append((code, "".join(map(chr, matched))))
    return sets


def dump() -> dict:
    """This interpreter's answers."""
    folds = [(code, chr(code).casefold()) for code in _codes() if chr(code).casefold() != chr(code)]
    return {
        "minor": sys.version_info.minor,
        "unicode": unicodedata.unidata_version,
        "ranges": {name: _ranges(test) for name, _, test in RANGE_TABLES},
        "maps": {
            "FOLD": folds,
            "LOWER_MAP": [(code, chr(code).lower()) for code in _codes() if chr(code).lower() != chr(code)],
            "UPPER_MAP": [(code, chr(code).upper()) for code in _codes() if chr(code).upper() != chr(code)],
            "TITLE_MAP": [(code, chr(code).title()) for code in _codes() if chr(code).title() != chr(code).upper()],
            "CASE": _case_sets(),
        },
    }


def _members(ranges) -> set[int]:
    return {code for low, high in ranges for code in range(low, high + 1)}


def _to_ranges(codes: set[int]) -> list[tuple[int, int]]:
    out: list[list[int]] = []
    for code in sorted(codes):
        if out and out[-1][1] == code - 1:
            out[-1][1] = code
        else:
            out.append([code, code])
    return [(a, b) for a, b in out]


def _rust_str(text: str) -> str:
    return "".join(c if c.isascii() and c.isprintable() and c not in '"\\' else f"\\u{{{ord(c):X}}}" for c in text)


def _range_body(ranges, indent: str) -> str:
    return "".join(f"{indent}(0x{a:X}, 0x{b:X}),\n" for a, b in ranges)


def _map_body(entries, indent: str) -> str:
    return "".join(f"{indent}(0x{code:X}, \"{_rust_str(value)}\"),\n" for code, value in entries)


def render(dumps: list[dict]) -> str:
    dumps = sorted(dumps, key=lambda d: d["minor"])
    versions = ", ".join(f"({d['minor']}, \"{d['unicode']}\")" for d in dumps)
    parts = [
        "// This Source Code Form is subject to the terms of the Mozilla Public\n"
        "// License, v. 2.0. If a copy of the MPL was not distributed with this\n"
        "// file, You can obtain one at https://mozilla.org/MPL/2.0/.\n\n"
        "// Generated by export/scripts/gen_text_tables.py; do not edit.\n\n"
        "//! Character classes of the interpreters of the gate, by their Unicode\n"
        f"//! databases ({', '.join('3.%d: %s' % (d['minor'], d['unicode']) for d in dumps)}).\n"
        "//! A table holds what every interpreter answers alike (`common`) and,\n"
        "//! per interpreter in the order of [`VERSIONS`], what it answers beyond\n"
        "//! that (`only`).\n\n"
        "use super::{MapTable, RangeTable};\n\n",
        "/// The interpreters (`sys.version_info.minor`) and their Unicode versions, oldest first.\n"
        f"pub(super) const VERSIONS: &[(u32, &str)] = &[{versions}];\n",
    ]
    for name, doc, _ in RANGE_TABLES:
        sets = [_members(d["ranges"][name]) for d in dumps]
        common = set.intersection(*sets)
        only = "".join(f"        &[\n{_range_body(_to_ranges(s - common), '            ')}        ],\n" for s in sets)
        parts.append(f"\n/// {doc}\npub(super) static {name}: RangeTable = RangeTable {{\n"
                     f"    common: &[\n{_range_body(_to_ranges(common), '        ')}    ],\n"
                     f"    only: &[\n{only}    ],\n}};\n")
    for name, doc in MAP_TABLES:
        maps = [dict((code, value) for code, value in d["maps"][name]) for d in dumps]
        common = {code: value for code, value in maps[0].items() if all(m.get(code) == value for m in maps)}
        only = "".join(
            f"        &[\n{_map_body(sorted((c, v) for c, v in m.items() if c not in common), '            ')}        ],\n"
            for m in maps)
        parts.append(f"\n/// {doc}\npub(super) static {name}: MapTable = MapTable {{\n"
                     f"    common: &[\n{_map_body(sorted(common.items()), '        ')}    ],\n"
                     f"    only: &[\n{only}    ],\n}};\n")
    return "".join(parts)


def _interpreters() -> list[str]:
    """An interpreter with the gate's lock for the reference and for every version of its matrix."""
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from _gate_golden import python_for  # noqa: PLC0415

    spec = tomllib.loads(REFERENCE_ENV.read_text(encoding="utf-8"))
    return [python_for(None), *(python_for(version) for version in spec.get("matrix", []))]


def collect() -> list[dict]:
    dumps = []
    for python in _interpreters():
        run = subprocess.run([python, "-P", str(Path(__file__).resolve()), "--dump"], capture_output=True, text=True,
                             check=True)
        dumps.append(json.loads(run.stdout))
    minors = [d["minor"] for d in dumps]
    if len(set(minors)) != len(minors):
        raise SystemExit(f"two interpreters of {REFERENCE_ENV.name} share a minor version: {minors}")
    return dumps


def main() -> int:
    if sys.argv[1:] == ["--dump"]:
        json.dump(dump(), sys.stdout)
        return 0
    dumps = collect()
    text = render(dumps)
    said = ", ".join(f"3.{d['minor']}: Unicode {d['unicode']}" for d in sorted(dumps, key=lambda d: d["minor"]))
    if sys.argv[1:] == ["--check"]:
        have = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if have != text:
            print(f"FAIL  {OUT.relative_to(ROOT)} is not what the interpreters of the gate give ({said}); "
                  f"run the script to rewrite it")
            return 1
        print(f"ok    {OUT.relative_to(ROOT)}: {said}")
        return 0
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(text, encoding="utf-8")
    print(f"wrote {OUT.relative_to(ROOT)} ({said})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
