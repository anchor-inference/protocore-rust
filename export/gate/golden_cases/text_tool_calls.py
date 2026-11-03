#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the text tool-call guard, recorded on the reference.

The pin's ``providers/text_tool_calls.py`` imports only the standard library,
so it is loaded straight from the pinned checkout (``PROTOCORE_PINNED_TREE``,
else ``export/scripts/_upstream.pinned_tree()``, which honours
``PROTOCORE_PINNED_DIR``).
It writes ``export/gate/golden/text_tool_calls.jsonl``, one JSON object per
line:

* ``{"case", "kind": "guard", "hold_limit", "chunks", "observed"}`` - the
  chunks fed in turn to a ``TextToolCallGuard([DSML])``; ``observed`` is
  what each ``feed`` released and ``holding`` after it, then ``finish()``
  as ``{"prose", "calls": [[name, arguments_json], ...]}``;
* ``{"case", "kind": "parse", "held", "observed"}`` - ``DSML.parse(held)``
  (``null`` or the same shape), ``DSML.is_call_block(held)`` and
  ``_canonical(held)``;
* ``{"case", "kind": "json", "value", "observed"}`` - ``_looks_like_json``.

``crates/protocore/tests/providers_golden_text_tool_calls.rs`` replays every
case on the crate and compares every answer.

    python export/gate/golden_cases/text_tool_calls.py --write   # record
    python export/gate/golden_cases/text_tool_calls.py --check   # compare with the file
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import random
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
OUT = ROOT / "export" / "gate" / "golden" / "text_tool_calls.jsonl"
#: The seed of the generated chunkings; fixed, so the file is reproducible.
SEED = 20261103


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    # The gate's own lookup: honours PROTOCORE_PINNED_DIR and checks the tree
    # out when it is missing or differs from the commit.
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    import _upstream  # noqa: PLC0415

    return _upstream.pinned_tree()


def _load(relative: str):
    source = _pinned_tree() / "protocore" / relative
    if not source.is_file():
        raise SystemExit(f"the pin's {relative} is not at {source}; set PROTOCORE_PINNED_TREE")
    spec = importlib.util.spec_from_file_location("_pinned_" + source.stem, source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


ttc = _load("providers/text_tool_calls.py")

FW = "\uff5c"


def _bars(bar: str) -> tuple[str, str]:
    return f"<{bar}DSML{bar}", f"</{bar}DSML{bar}"


def block(bar: str, invokes: list[tuple[str, list[tuple[str, str, str]]]], close: bool = True) -> str:
    """A DSML block in one spelling: invokes of (name, [(param, attrs, value)])."""
    o, c = _bars(bar)
    out = [f"{o}tool_calls>\n"]
    for name, params in invokes:
        out.append(f'{o}invoke name="{name}">\n')
        for param, attrs, value in params:
            out.append(f'{o}parameter name="{param}"{attrs}>{value}{c}parameter>\n')
        out.append(f"{c}invoke>\n")
    if close:
        out.append(f"{c}tool_calls>")
    return "".join(out)


READ = ("read_file", [("path", ' string="true"', "notes/todo.md"), ("limit", ' string="false"', "40")])
TYPED = ("search", [
    ("query", "", "  \u043f\u0440\u0438\u0432\u0435\u0442 world  "),
    ("options", "", '{"follow": true, "depth": 2.50, "big": 123456789012345678901234567890}'),
    ("tags", "", '["a", "\u00e9"]'),
    ("flag", "", "false"),
    ("nothing", "", "null"),
    ("num", "", "-1.5e3"),
    ("bad", "", "{not json"),
    ("lead", "", "007"),
])
EMPTY = ("ping", [])

BLOCKS = {
    "full_double": block(FW * 2, [READ]),
    "full_single": block(FW, [READ, TYPED]),
    "ascii": block("|", [TYPED, EMPTY]),
    "unclosed": block(FW, [READ], close=False),
    "unclosed_newline": block(FW, [READ], close=False) + "\n",
    "no_invoke": f"<{FW}DSML{FW}tool_calls>\nnothing here\n</{FW}DSML{FW}tool_calls>",
    "cut": block(FW, [READ])[:60],
    "mixed_close": block(FW * 2, [READ]).replace(f"</{FW}{FW}DSML{FW}{FW}tool_calls>", "</|DSML|tool_calls>"),
}

PROSE = [
    "", "Checking now.", "Let me look at that file first.\n\n", "Done.\n", "  a <b> c  ", "\u4f60\u597d\uff0c",
    "a <", "prose with a stray <|DSM and more", "x\u00a0y",
]


def _parsed(parsed) -> object:
    if parsed is None:
        return None
    return {"prose": parsed.prose, "calls": [[c.name, c.arguments_json] for c in parsed.calls]}


def _guard(hold_limit: int, chunks: list[str]) -> list[object]:
    guard = ttc.TextToolCallGuard([ttc.DSML], hold_limit=hold_limit)
    observed: list[object] = []
    for chunk in chunks:
        observed.append([guard.feed(chunk), guard.holding])
    observed.append(_parsed(guard.finish()))
    return observed


def _chunkings(text: str, rng: random.Random, count: int) -> list[list[str]]:
    out = [[text], list(text)]
    for _ in range(count):
        cuts = sorted(rng.sample(range(1, len(text)), min(len(text) - 1, rng.randint(1, 8)))) if len(text) > 1 else []
        pieces, start = [], 0
        for cut in cuts:
            pieces.append(text[start:cut])
            start = cut
        pieces.append(text[start:])
        out.append(pieces)
    return out


def cases() -> list[dict]:
    rng = random.Random(SEED)
    out: list[dict] = []
    n = 0
    for name, body in BLOCKS.items():
        for before, after in [("", ""), (PROSE[2], ""), ("", "\n\n" + PROSE[3]), (PROSE[1] + " ", " " + PROSE[5])]:
            text = before + body + after
            for chunks in _chunkings(text, rng, 3):
                for hold_limit in (ttc.DEFAULT_HOLD_LIMIT, 50, 1):
                    # One character at a time only at the default limit: the
                    # case is long, and the limits are covered by the others.
                    if len(chunks) == len(text) > 1 and hold_limit != ttc.DEFAULT_HOLD_LIMIT:
                        continue
                    n += 1
                    out.append({"case": f"guard_{name}_{n}", "kind": "guard", "hold_limit": hold_limit,
                                "chunks": chunks, "observed": _guard(hold_limit, chunks)})
    for prose in PROSE:
        for chunks in _chunkings(prose, rng, 2) if prose else [[""]]:
            n += 1
            out.append({"case": f"guard_prose_{n}", "kind": "guard", "hold_limit": ttc.DEFAULT_HOLD_LIMIT,
                        "chunks": chunks, "observed": _guard(ttc.DEFAULT_HOLD_LIMIT, chunks)})
    # A mention of the markup in prose, released once the hold limit passes.
    mention = f"The <{FW}DSML{FW} markup is what DeepSeek writes; " + "words " * 40
    for hold_limit in (20, 200, ttc.DEFAULT_HOLD_LIMIT):
        n += 1
        out.append({"case": f"guard_mention_{n}", "kind": "guard", "hold_limit": hold_limit,
                    "chunks": mention.split(" "), "observed": _guard(hold_limit, mention.split(" "))})
    for name, body in BLOCKS.items():
        for held in (body, body + "\n\ntrailing prose", "  " + body):
            out.append({"case": f"parse_{name}_{len(out)}", "kind": "parse", "held": held, "observed": [
                _parsed(ttc.DSML.parse(held)), ttc.DSML.is_call_block(held), ttc._canonical(held)]})
    for value in ["{", "[1]", '"s"', "true", "false", "null", "1", "-2.5", "1e5", "1.", ".5", "+1", "0x1", "",
                  "nul", "\u0661\u0662", "12abc", "-", "1E-3"]:
        out.append({"case": f"json_{len(out)}", "kind": "json", "value": value,
                    "observed": ttc._looks_like_json(value)})
    return out


def _render(items: list[dict]) -> str:
    return "".join(json.dumps(item, ensure_ascii=False) + "\n" for item in items)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    text = _render(cases())
    if args.write:
        OUT.parent.mkdir(parents=True, exist_ok=True)
        OUT.write_text(text, encoding="utf-8")
        print(f"wrote {OUT.relative_to(ROOT)}: {text.count(chr(10))} cases")
        return 0
    if not OUT.is_file() or OUT.read_text(encoding="utf-8") != text:
        print(f"{OUT.relative_to(ROOT)} is not what the pin answers now; run --write", file=sys.stderr)
        return 1
    print(f"{OUT.relative_to(ROOT)}: {text.count(chr(10))} cases, as the pin answers")
    return 0


if __name__ == "__main__":
    sys.exit(main())
