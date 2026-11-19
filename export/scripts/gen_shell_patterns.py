#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The shell policy's deny patterns as the pin's ``re`` matches them.

``protocore/safety/shell.py`` compiles its deny list with Python's ``re`` and
``re.IGNORECASE``. Python's ``\\s``, ``\\w``, ``\\b``, its case folding (with
its own fixes: ``ſ`` is an ``s``, the Kelvin sign a ``k``, the dotless ``ı``
an ``i``) and its ``$`` are not those of a Rust engine, and a denial the pin
makes must be one the crate makes. So the crate does not interpret the
patterns: this script parses every pattern with the pin interpreter's own
parser (``re._parser``), and for every atom of it - a literal, a class, an
escape, ``.`` - asks that interpreter which code points it matches (compiled
alone, with the pattern's flags, over every code point). The atom becomes
the explicit set; anchors and word boundaries become lookarounds over the
explicit word set. No case-insensitive flag is left for the crate's engine.

The answer depends on the interpreter's Unicode database, so the table is
written for the reference interpreter and the two of its matrix
(``export/gate/reference_env.toml``); the binding picks the running one's.

    python3 export/scripts/gen_shell_patterns.py --write   # rewrite the crate file
    python3 export/scripts/gen_shell_patterns.py --check   # the crate file is what the pin gives

One interpreter's table alone (what ``--write`` collects):

    <python> -P export/scripts/gen_shell_patterns.py --dump <pinned tree>
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
OUT = REPO_ROOT / "crates" / "protocore" / "src" / "safety" / "patterns.rs"
REFERENCE_ENV = REPO_ROOT / "export" / "gate" / "reference_env.toml"
MAX_CODE_POINT = 0x10FFFF
SURROGATES = range(0xD800, 0xE000)
# Lone surrogates cannot reach a Rust string; the binding hands U+FFFD in
# their place, which is exact only while every atom treats them alike.
REPLACEMENT = 0xFFFD


def _dump(tree: str) -> dict:
    import re
    import unicodedata
    from re import _compiler, _constants as c, _parser  # noqa: PLC2701

    sys.path.insert(0, tree)
    from protocore.safety import shell  # noqa: PLC0415

    every = "".join(chr(cp) for cp in range(MAX_CODE_POINT + 1) if cp not in SURROGATES)
    index = [cp for cp in range(MAX_CODE_POINT + 1) if cp not in SURROGATES]
    classes: list[list[list[int]]] = []
    seen: dict[tuple, int] = {}

    def intern(points: list[int]) -> int:
        ranges: list[list[int]] = []
        for cp in points:
            if ranges and ranges[-1][1] == cp - 1:
                ranges[-1][1] = cp
            else:
                ranges.append([cp, cp])
        key = tuple(map(tuple, ranges))
        if key not in seen:
            seen[key] = len(classes)
            classes.append(ranges)
        return seen[key]

    def atom_set(state, node, flags) -> int:
        sub = _parser.SubPattern(state, [node])
        compiled = _compiler.compile(sub, flags)
        points = [index[m.start()] for m in compiled.finditer(every)]
        for m in compiled.finditer(every):
            if m.end() - m.start() != 1:
                raise SystemExit(f"an atom matched {m.end() - m.start()} characters: {node!r}")
        replacement = bool(compiled.fullmatch(chr(REPLACEMENT)))
        for cp in SURROGATES:
            if bool(compiled.fullmatch(chr(cp))) != replacement:
                raise SystemExit(f"atom {node!r} tells U+{cp:04X} from U+FFFD; the binding's replacement is not exact")
        return intern(points)

    word = intern([cp for cp in index if re.fullmatch(r"\w", chr(cp))])
    space = intern([cp for cp in index if chr(cp).isspace()])
    if space != intern([cp for cp in index if re.fullmatch(r"\s", chr(cp))]):
        raise SystemExit("str.isspace and \\s disagree")

    def mark(i: int) -> str:
        return f"\u0000{i}\u0000"

    W = mark(word)

    def emit(state, items, flags, relaxed=False) -> str:
        """The pattern; ``relaxed`` leaves the lookarounds out (a superset)."""
        out = []
        for op, av in items:
            if op in (c.LITERAL, c.NOT_LITERAL, c.IN, c.ANY):
                out.append(mark(atom_set(state, (op, av), flags)))
            elif op is c.SUBPATTERN:
                _group, add, delete, p = av
                if add or delete:
                    raise SystemExit("scoped flags are not translated")
                out.append("(?:" + emit(state, p, flags, relaxed) + ")")
            elif op is c.BRANCH:
                out.append("(?:" + "|".join(emit(state, b, flags, relaxed) for b in av[1]) + ")")
            elif op in (c.MAX_REPEAT, c.MIN_REPEAT):
                lo, hi, p = av
                body = "(?:" + emit(state, p, flags, relaxed) + ")"
                rep = f"{{{lo},}}" if hi is c.MAXREPEAT else f"{{{lo},{hi}}}"
                out.append(body + rep + ("?" if op is c.MIN_REPEAT else ""))
            elif op is c.AT:
                multiline = bool(flags & re.MULTILINE)
                if av is c.AT_BEGINNING:
                    out.append(r"(?m:^)" if multiline else r"\A")
                elif av is c.AT_END:
                    out.append(r"(?m:$)" if multiline else ("" if relaxed else r"(?=\n?\z)"))
                elif av is c.AT_BEGINNING_STRING:
                    out.append(r"\A")
                elif av is c.AT_END_STRING:
                    out.append(r"\z")
                elif av is c.AT_BOUNDARY:
                    out.append("" if relaxed else f"(?:(?<={W})(?!{W})|(?<!{W})(?={W}))")
                elif av is c.AT_NON_BOUNDARY:
                    out.append("" if relaxed else f"(?:(?<={W})(?={W})|(?<!{W})(?!{W}))")
                else:
                    raise SystemExit(f"anchor {av} is not translated")
            else:
                raise SystemExit(f"{op} is not translated")
        return "".join(out)

    rules = []
    for (pattern, reason), (compiled, compiled_reason) in zip(shell._DENY_PATTERNS, shell._COMPILED, strict=True):
        assert compiled.pattern == pattern and compiled_reason == reason
        parsed = _parser.parse(pattern, re.IGNORECASE)
        flags = parsed.state.flags
        if flags != compiled.flags:
            raise SystemExit(f"flags of {pattern!r}: parsed {flags}, compiled {compiled.flags}")
        rules.append({"pattern": pattern, "reason": reason, "template": emit(parsed.state, parsed, flags),
                      "prefilter": emit(parsed.state, parsed, flags, relaxed=True)})
    return {
        "python": ".".join(map(str, sys.version_info[:3])),
        "unicode": unicodedata.unidata_version,
        "cmdpos": shell._CMDPOS,
        "word": word,
        "space": space,
        "classes": classes,
        "rules": rules,
    }


def _rust_class(ranges: list[list[int]]) -> str:
    if not ranges:
        return r"[^\x{0}-\x{10FFFF}]"
    if len(ranges) == 1 and ranges[0][0] == ranges[0][1]:
        return f"\\x{{{ranges[0][0]:X}}}"
    parts = "".join(
        f"\\x{{{lo:X}}}" if lo == hi else f"\\x{{{lo:X}}}-\\x{{{hi:X}}}" for lo, hi in ranges
    )
    return f"[{parts}]"


def _rust_str(text: str) -> str:
    return json.dumps(text, ensure_ascii=False).replace("\\u0000", "\\u{0}")


def render(tables: list[dict]) -> str:
    first = tables[0]
    for other in tables[1:]:
        if [(r["pattern"], r["reason"]) for r in other["rules"]] != [(r["pattern"], r["reason"]) for r in first["rules"]]:
            raise SystemExit("the interpreters disagree on the pin's deny list")
    lines = [
        "// This Source Code Form is subject to the terms of the Mozilla Public",
        "// License, v. 2.0. If a copy of the MPL was not distributed with this",
        "// file, You can obtain one at https://mozilla.org/MPL/2.0/.",
        "",
        "// Generated by export/scripts/gen_shell_patterns.py from protocore/safety/shell.py",
        "// at the pinned revision; do not edit.",
        "",
        "//! The deny list of `protocore/safety/shell.py` as the pin's `re` matches it, one",
        "//! table per interpreter: every atom is the explicit set of code points that",
        "//! interpreter matched for it; `\\0N\\0` in a template stands for class `N`.",
        "",
        "#![allow(clippy::all, reason = \"generated tables\")]",
        "",
        "/// `_CMDPOS`.",
        f"pub const CMDPOS: &str = {_rust_str(first['cmdpos'])};",
        "",
        "/// `(pattern, reason)` of `_DENY_PATTERNS`, in order.",
        "pub const DENY_PATTERNS: &[(&str, &str)] = &[",
    ]
    for rule in first["rules"]:
        lines.append(f"    ({_rust_str(rule['pattern'])}, {_rust_str(rule['reason'])}),")
    lines += ["];", "", "/// One interpreter's translation of the list.", "#[non_exhaustive]", "pub struct Table {",
              "    /// `major.minor` of the interpreter.", "    pub python: &'static str,",
              "    /// Its `unicodedata.unidata_version`.", "    pub unicode: &'static str,",
              "    /// The class of `\\w` (word boundaries) and of `str.isspace`.",
              "    pub word: usize,", "    pub space: usize,",
              "    /// Classes, as engine syntax.", "    pub classes: &'static [&'static str],",
              "    /// Code point ranges of the classes, inclusive.",
              "    pub ranges: &'static [&'static [(u32, u32)]],",
              "    /// One template per rule of [`DENY_PATTERNS`].",
              "    pub templates: &'static [&'static str],",
              "    /// The same without its lookarounds: a superset, for a linear-time engine.",
              "    pub prefilters: &'static [&'static str],", "}", "",
              "/// The tables, the reference interpreter's first.", "pub const TABLES: &[Table] = &["]
    for table in tables:
        lines += ["    Table {",
                  f"        python: {_rust_str('.'.join(table['python'].split('.')[:2]))},",
                  f"        unicode: {_rust_str(table['unicode'])},",
                  f"        word: {table['word']},", f"        space: {table['space']},",
                  "        classes: &["]
        lines += [f"            r\"{_rust_class(ranges)}\"," for ranges in table["classes"]]
        lines += ["        ],", "        ranges: &["]
        for ranges in table["classes"]:
            lines.append("            &[" + ", ".join(f"(0x{lo:X}, 0x{hi:X})" for lo, hi in ranges) + "],")
        lines += ["        ],", "        templates: &["]
        lines += [f"            {_rust_str(rule['template'])}," for rule in table["rules"]]
        lines += ["        ],", "        prefilters: &["]
        lines += [f"            {_rust_str(rule['prefilter'])}," for rule in table["rules"]]
        lines += ["        ],", "    },"]
    lines += ["];", ""]
    return "\n".join(lines)


def formatted(text: str) -> str:
    """The file as ``cargo fmt`` leaves it (the gate's ``fmt`` step)."""
    edition = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["edition"]
    run = subprocess.run(["rustfmt", "--edition", str(edition), "--emit", "stdout"], input=text.encode(),
                         capture_output=True, check=False, cwd=str(REPO_ROOT))
    if run.returncode != 0:
        raise SystemExit("rustfmt refused the generated file: " + run.stderr.decode("utf-8", "replace")[-2000:])
    return run.stdout.decode("utf-8")


def collect() -> list[dict]:
    sys.path.insert(0, str(REPO_ROOT / "export" / "scripts"))
    from _gate_golden import python_for  # noqa: PLC0415
    from _upstream import pinned_tree  # noqa: PLC0415

    tree = pinned_tree()
    spec = tomllib.loads(REFERENCE_ENV.read_text(encoding="utf-8"))
    tables = []
    for version in [None, *spec.get("matrix", [])]:
        python = python_for(version)
        env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTHON", "VIRTUAL_ENV"))}
        env.update({"PYTHONDONTWRITEBYTECODE": "1", "PYTHONHASHSEED": "0"})
        run = subprocess.run([python, "-P", __file__, "--dump", str(tree)], capture_output=True, check=False, env=env)
        if run.returncode != 0:
            sys.stderr.write(run.stderr.decode("utf-8", "replace")[-4000:])
            raise SystemExit(f"the pin's interpreter {version or 'reference'} could not answer")
        tables.append(json.loads(run.stdout))
    return tables


def main() -> int:
    if sys.argv[1:2] == ["--dump"]:
        sys.stdout.write(json.dumps(_dump(sys.argv[2])))
        return 0
    if sys.argv[1:] not in (["--write"], ["--check"]):
        print(__doc__)
        return 2
    text = formatted(render(collect()))
    if sys.argv[1] == "--write":
        OUT.write_text(text, encoding="utf-8")
        print(f"wrote {OUT.relative_to(REPO_ROOT)}")
        return 0
    if OUT.read_text(encoding="utf-8") != text:
        print(f"FAIL  {OUT.relative_to(REPO_ROOT)} is not what the pin's interpreters give; run --write")
        return 1
    print(f"ok    {OUT.relative_to(REPO_ROOT)}: what the pin's interpreters give")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
