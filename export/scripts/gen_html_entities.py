#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Regenerate the character-reference tables the terminal-answer normalizer reads.

The reference unescapes a terminal answer with the standard library's HTML
entity resolver, whose behaviour is three tables: the HTML5 named references,
the code points that resolve to something other than themselves, and the code
points that resolve to nothing at all. Hand-copying 2,000-odd rows is how a
table drifts, so they are emitted from the interpreter that defines them and
spliced between the markers in the module that reads them.

Run after changing the Python floor:

    python3 export/scripts/gen_html_entities.py --write
"""
from __future__ import annotations

import argparse
import html
import sys
import unicodedata
from html.entities import html5
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DEST = REPO_ROOT / "crates/protocore/src/runtime/terminal_payload_normalize.rs"
BEGIN = "// ---- generated: character-reference tables ----"
END = "// ---- end generated ----"


# Characters a reader cannot see in a literal: controls, format characters
# (zero-width space, word joiner, soft hyphen, ...), separators other than the
# plain space, combining marks standing alone, and unassigned or private code
# points. Each is written as a `\u{...}` escape so the table says what it holds.
_ESCAPED_CATEGORIES = {"Cc", "Cf", "Cs", "Co", "Cn", "Zl", "Zp", "Zs", "Mn", "Me"}


def rust_str(text: str) -> str:
    out = ['"']
    for ch in text:
        if ch == '"':
            out.append('\\"')
        elif ch == "\\":
            out.append("\\\\")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\t":
            out.append("\\t")
        elif ch != " " and unicodedata.category(ch) in _ESCAPED_CATEGORIES:
            out.append(f"\\u{{{ord(ch):x}}}")
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def render() -> str:
    names = sorted(html5.items())
    lines = [
        BEGIN,
        "//",
        f"// Emitted by export/scripts/gen_html_entities.py from Python "
        f"{sys.version_info.major}.{sys.version_info.minor}. Do not edit by hand.",
        "",
        "/// The HTML5 named references, sorted so a lookup can bisect.",
        "///",
        "/// Both spellings of a name are rows of their own: the standard admits a",
        "/// subset of the names without their closing semicolon, and which subset it",
        "/// is is exactly what this table says.",
        f"static NAMED_REFERENCES: [(&str, &str); {len(names)}] = [",
    ]
    for name, value in names:
        lines.append(f"    ({rust_str(name)}, {rust_str(value)}),")
    lines.append("];")
    lines.append("")

    invalid_charrefs = sorted(html._invalid_charrefs.items())  # type: ignore[attr-defined]
    lines.append("/// The code points that resolve to some other character.")
    lines.append("///")
    lines.append("/// Mostly the Windows-1252 range a numeric reference is written in when")
    lines.append("/// the author meant a typographic character and the encoding was guessed.")
    lines.append(
        f"static INVALID_CHARREFS: [(u32, &str); {len(invalid_charrefs)}] = ["
    )
    for code, value in invalid_charrefs:
        lines.append(f"    (0x{code:04x}, {rust_str(value)}),")
    lines.append("];")
    lines.append("")

    invalid_codepoints = sorted(html._invalid_codepoints)  # type: ignore[attr-defined]
    lines.append("/// The code points that resolve to nothing at all.")
    lines.append(
        f"static INVALID_CODEPOINTS: [u32; {len(invalid_codepoints)}] = ["
    )
    row: list[str] = []
    for code in invalid_codepoints:
        row.append(f"0x{code:04x},")
        if len(row) == 8:
            lines.append("    " + " ".join(row))
            row = []
    if row:
        lines.append("    " + " ".join(row))
    lines.append("];")
    lines.append("")
    lines.append(END)
    return "\n".join(lines)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write", action="store_true", help="splice into the module")
    mode.add_argument(
        "--check", action="store_true",
        help="fail when the module's tables are not what the generator renders",
    )
    args = parser.parse_args(argv)
    block = render()
    if not args.write and not args.check:
        sys.stdout.write(block + "\n")
        return 0
    text = DEST.read_text(encoding="utf-8")
    start = text.index(BEGIN)
    stop = text.index(END) + len(END)
    spliced = text[:start] + block + text[stop:]
    if args.check:
        from _generated import check_generated

        return check_generated(
            DEST, spliced, "python3 export/scripts/gen_html_entities.py --write"
        )
    DEST.write_text(spliced, encoding="utf-8")
    print(f"wrote {DEST}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
