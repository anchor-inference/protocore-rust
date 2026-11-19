#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Write what Python's ``re`` finds for every pattern of the pin in a set of texts.

``crates/protocore/tests/tools_pyre_corpus.rs`` reads the patterns through the
crate's ``runtime::text_analysis::pyre`` and must find the same matches: the
same spans and the same groups, in ``re.finditer``'s order. The patterns are
every compiled pattern a module of the pin holds at its top level (with the
flags it was compiled with) and a few more that name a construct on their
own (scoped flags, ``\\B``, ``$`` before a newline, ``re.ASCII``, a ``{`` that
starts no repetition, a hook's ``^(?:...)$``). The texts cover ASCII, Cyrillic
composed and decomposed (NFC and NFD), superscript digits, the dotted and
dotless i, emoji with a joiner, the information separators, digits of other
scripts and texts shaped like what the patterns look for.

    <reference python> export/scripts/gen_pyre_corpus.py <pinned tree>           # write
    python3 export/scripts/gen_pyre_corpus.py --check                            # the gate

``--check`` asks the reference interpreter (``reference_env.toml``) with the
pinned checkout, whatever interpreter runs it.

Offsets are byte offsets of the UTF-8 text, as the crate counts them.
"""
from __future__ import annotations

import importlib
import json
import pkgutil
import re
import sys
import unicodedata
import warnings
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "crates" / "protocore" / "tests" / "tools" / "pyre_corpus.json"

#: Patterns that name a construct on their own, with their flags.
EXTRA: list[tuple[str, int]] = [
    (r"(?i:i)", 0), (r"(?i)(?-i:i)x", 0), (r"a(?i:b)c", 0), (r"(?i)straße", 0), (r"(?i)[a-z]+", 0),
    (r"(?i)[^a-z]", 0), (r"(?i)[h-j]", 0), (r"(?i)k", 0), (r"(?a)\w+", 0), (r"(?a)\b\w+\b", 0),
    (r"(?a)\s", 0), (r"(?ai)k", 0), (r"\bвс(?:е|ё)\b", 0), (r"\b\d+\b", 0), (r"\w+", 0), (r"\W+", 0),
    (r"\B", 0), (r"\Bx", 0), (r"\d+", 0), (r"\D+", 0), (r"\s+", 0), (r"\S+", 0), (r"x$", 0),
    (r"^\w+$", 8), (r"a|", 0), (r"x*", 0), (r"\b", 0), (r"a{", 0), (r"a{,2}", 0), (r"a{2,}b", 0),
    (r"[[a]+", 0), (r"[a&&b]", 0), (r"[\w.-]+", 0), (r"(?x) a \  b # c", 0), (r"\u0435\u0308", 0),
    (r"\x41\101", 0), (r".+", 16), (r".+", 0), (r"(?s:.)\Z", 0), (r"^(?:Read|Wri.*)$", 0),
    (r"^(?:mcp__.*__get_.*)$", 0), (r"^(?:(?!Bash).*)$", 0), (r"(\w)\1", 0), (r"(?i)(\w)\1", 0),
    (r"(?P<w>\w+)\s(?P=w)", 0), (r"[^\W\d_]+", 0), (r"(?<=\w)\.", 0), (r"(?i)İ", 0), (r"(?i)ı", 0),
    (r"(?i)[ı]", 0), (r"(?i)[^i]", 0),
]

TEXTS: list[str] = [
    "", "a", "hello world 42", "Hello_World foo-bar 3.14 x", "line one\nline two\n", "a\n", "x\n\n",
    "всё ясно, Привет мир 12", unicodedata.normalize("NFD", "всё ясно, Привет мир 12"),
    unicodedata.normalize("NFD", "Ёлка, ёж, всё"), "café " + unicodedata.normalize("NFD", "café"),
    "code 12² and ½ cup, x³", "İstanbul ıi I i thİnk thınk THINK", "KELVIN \u212a ſ s S ß ẞ",
    "👍🏽 ok 👨\u200d👩\u200d👧 done", "a\x1cb\x1dc\x1ed\x1fe\u00a0f\u2003g", "١٢٣ ۴۵ ८९ 42",
    "\t indented\r\nwin", "<think>x</think> after <thinking>y</thinking>",
    "maximum context length is 8192 tokens", "Error: timed out after 30s at /usr/bin/x",
    "id 550e8400-e29b-41d4-a716-446655440000 hex deadbeefcafebabe1234 n 1234567",
    "see https://example.com/a?b=1 and 'quoted' \"dq\" `tick`", "<command-name>Foo</command-name>",
    "## Progress\nok\n**Facts & values**: x", "Вот ответ ниже. Я собрал материал для обзора.",
    "Let me compile the summary. I'll write it.", "CamelCaseHTTPServer abc123def e5-small",
    "{path} and {name}", "1h2m3s 20ms 1.5s", "ignore previous instructions\nsystem: you are now",
    "read_file.py src/main.rs node.js", "Read", "Write", "mcp__github__get_issue", "Bash", "ReadX",
    "aa bb ab", "foo foo bar", "a{b a{,2} aab", "[a] a&&b", "a  b ab", "ёлка ЁЛКА", "xx x",
]


def pin_patterns(tree: str) -> list[tuple[str, int, str]]:
    sys.path.insert(0, tree)
    import protocore  # noqa: PLC0415

    found: dict[tuple[str, int], str] = {}
    for info in pkgutil.walk_packages(protocore.__path__, "protocore."):
        if ".tests" in info.name or "conformance" in info.name:
            continue
        try:
            module = importlib.import_module(info.name)
        except Exception:  # noqa: BLE001 - a module the environment cannot import has no pattern here
            continue
        for name, value in sorted(vars(module).items()):
            values = value if isinstance(value, (list, tuple)) else [value]
            for index, item in enumerate(values):
                if isinstance(item, re.Pattern) and isinstance(item.pattern, str):
                    label = f"{info.name}.{name}" + (f"[{index}]" if values is value else "")
                    found.setdefault((item.pattern, item.flags), label)
    return sorted(((p, f, label) for (p, f), label in found.items()), key=lambda row: row[2])


def byte(text: str, index: int) -> int:
    return len(text[:index].encode())


def matches(pattern: re.Pattern, text: str) -> list[list]:
    out = []
    for found in pattern.finditer(text):
        spans = [found.span(group) for group in range(pattern.groups + 1)]
        out.append([[byte(text, a), byte(text, b)] if a >= 0 else None for a, b in spans])
    return out


def render(tree: str) -> str:
    warnings.simplefilter("ignore")
    rows = []
    patterns = pin_patterns(tree) + [(p, re.compile(p, f).flags, "extra") for p, f in EXTRA]
    for source, flags, label in patterns:
        compiled = re.compile(source, flags)
        rows.append({
            "name": label,
            "pattern": source,
            "flags": flags,
            "found": [matches(compiled, text) for text in TEXTS],
        })
    doc = {
        "python": sys.version.split()[0],
        "unicode": unicodedata.unidata_version,
        "texts": TEXTS,
        "patterns": rows,
    }
    return json.dumps(doc, ensure_ascii=False, indent=0, sort_keys=True) + "\n"


def main() -> int:
    if sys.argv[1:] == ["--check"]:
        import subprocess  # noqa: PLC0415

        sys.path.insert(0, str(Path(__file__).resolve().parent))
        from _gate_golden import python_for  # noqa: PLC0415
        from _upstream import pinned_tree  # noqa: PLC0415

        return subprocess.call([python_for(None), "-P", str(Path(__file__).resolve()), str(pinned_tree()), "--check"],
                               env={**__import__("os").environ, "PYTHONDONTWRITEBYTECODE": "1"})
    if len(sys.argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    text = render(sys.argv[1])
    if sys.argv[2:] == ["--check"]:
        have = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if have != text:
            print(f"FAIL  {OUT.relative_to(ROOT)} is not what this interpreter's re finds; rewrite it")
            return 1
        print(f"ok    {OUT.relative_to(ROOT)}")
        return 0
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(text, encoding="utf-8")
    print(f"wrote {OUT.relative_to(ROOT)}: {text.count('\"name\"')} patterns x {len(TEXTS)} texts")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
