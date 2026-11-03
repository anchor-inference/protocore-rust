#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Write ``html_entities.rs``: the tables of Python's ``html.unescape``.

``html.entities.html5`` (the named character references, with and without
the trailing ``;``), ``html._invalid_charrefs`` and ``html._invalid_codepoints``
of the interpreter that runs this, for the ``striptags`` filter.

    python3 gen_html_entities.py          # write the file
    python3 gen_html_entities.py --check  # exit 1 when the file differs
"""
import html
import html.entities
import sys
from pathlib import Path

OUT = Path(__file__).with_name("html_entities.rs")


def rust_str(text: str) -> str:
    return '"' + "".join(c if c.isascii() and c.isprintable() and c not in '"\\' else f"\\u{{{ord(c):x}}}"
                         for c in text) + '"'


def render() -> str:
    lines = [
        "// This Source Code Form is subject to the terms of the Mozilla Public",
        "// License, v. 2.0. If a copy of the MPL was not distributed with this",
        "// file, You can obtain one at https://mozilla.org/MPL/2.0/.",
        "",
        "//! Python's `html.unescape` tables, written by `gen_html_entities.py` (do not edit).",
        "",
        "/// `html.entities.html5`, sorted by name.",
        "pub(crate) const HTML5: &[(&str, &str)] = &[",
    ]
    for name in sorted(html.entities.html5):
        lines.append(f"    ({rust_str(name)}, {rust_str(html.entities.html5[name])}),")
    lines += ["];", "", "/// `html._invalid_charrefs`, sorted.", "pub(crate) const INVALID_CHARREFS: &[(u32, &str)] = &["]
    for num in sorted(html._invalid_charrefs):
        lines.append(f"    ({num:#x}, {rust_str(html._invalid_charrefs[num])}),")
    lines += ["];", "", "/// `html._invalid_codepoints`, sorted.", "pub(crate) const INVALID_CODEPOINTS: &[u32] = &["]
    for num in sorted(html._invalid_codepoints):
        lines.append(f"    {num:#x},")
    lines += ["];", ""]
    return "\n".join(lines)


def main() -> int:
    text = render()
    if sys.argv[1:] == ["--check"]:
        same = OUT.exists() and OUT.read_text(encoding="utf-8") == text
        print(f"html_entities.rs {'up to date' if same else 'DIFFERS from html.entities'}")
        return 0 if same else 1
    OUT.write_text(text, encoding="utf-8")
    print(f"wrote {OUT.name}: {len(html.entities.html5)} names")
    return 0


if __name__ == "__main__":
    sys.exit(main())
