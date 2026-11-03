#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the compaction wire format, asked of the pin.

Writes ``export/gate/golden/wire_format.jsonl`` (one case per line), which
``crates/protocore/tests/golden_wire_format.rs`` replays:

    python export/gate/golden_cases/wire_format.py --out <file>
    python export/gate/golden_cases/wire_format.py --check

``{"case", "kind": "render", "ref", "variant", "observed": text}`` and
``{"case", "kind": "parse", "text", "observed": {"is": bool, "parsed": null |
{"ref", "variant"} | {"error": class}}}``. The texts are rendered
placeholders, legacy frames, and seeded mutations of both (pads, stray
characters, odd digits, surrounding whitespace, a second line).
"""
from __future__ import annotations

import random
import sys
from pathlib import Path

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/wire_format.py", "wire_format.jsonl", ["--out", "{out}"],
                           to_file=True))

sys.path.insert(0, str(Path(__file__).resolve().parent))

from _context_golden import write_cases  # noqa: E402

from protocore.contracts.types import CompactionSourceRef  # noqa: E402
from protocore.runtime import wire_format as wf  # noqa: E402

OUT = Path(__file__).resolve().parents[1] / "golden" / "wire_format.jsonl"

REFS = [
    dict(blob_ref="blob-1", sha256="ab12", original_tokens=42, label="tool_result"),
    dict(blob_ref="b", sha256="", original_tokens=0, label="", tool_name="Read", preview="x"),
    dict(blob_ref="mem://t/1", sha256="F" * 64, original_tokens=10**12, label="reference_block",
         tool_name="Привет|мир", preview="line one\nline two | ünï ✓ 𝄞"),
    dict(blob_ref="r", sha256="0", original_tokens=7, label="tool_result", tool_name="a", preview="ab"),
    dict(blob_ref="r", sha256="0", original_tokens=7, label="tool_result", tool_name="abc", preview="abcd"),
]

STATIC = [
    "", "   ", "PROTOCOL_COMPACTED_TOOL_RESULT_V1", "PROTOCOL_COMPACTED_TOOL_RESULT_V1:",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|tool_result",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:RERUN|b|ff|7|tool_result||",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:OTHER|b|ff|7|l||",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT||ff|7|l||",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|zz|7|l||",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|-7|l||",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|٤٢|l||",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|YQ|",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|YQ==|YWI=",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|Y|",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|YW=Jj|",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|Y!Q=*=|",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|_-8=|",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|YWJj====|",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|YWJjZA==ZQ==|",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|/w==|",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l|a|b|c",
    "  \t PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l||\nsecond line\n",
    "\x1cPROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l||\x1f",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l||\r\n",
    "xPROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ff|7|l||",
]


def parse_answer(text: str) -> dict:
    try:
        parsed = wf.parse_compacted_placeholder(text)
    except Exception as error:  # noqa: BLE001 - the class is the answer
        return {"is": wf.is_compacted_placeholder(text), "parsed": {"error": type(error).__name__}}
    if parsed is None:
        return {"is": wf.is_compacted_placeholder(text), "parsed": None}
    ref, variant = parsed
    return {"is": wf.is_compacted_placeholder(text),
            "parsed": {"ref": ref.model_dump(mode="json"), "variant": variant}}


def mutate(rng: random.Random, text: str) -> str:
    chars = list(text)
    for _ in range(rng.randint(1, 3)):
        op = rng.random()
        pos = rng.randint(0, len(chars))
        if op < 0.4:
            chars.insert(pos, rng.choice("=!*-_ \n|aZ09/+é"))
        elif op < 0.7 and chars:
            del chars[min(pos, len(chars) - 1)]
        elif chars:
            chars[min(pos, len(chars) - 1)] = rng.choice("=A_-|")
    return "".join(chars)


def main() -> int:
    out = OUT
    if "--out" in sys.argv:
        out = Path(sys.argv[sys.argv.index("--out") + 1])
    cases: list[dict] = []
    texts = list(STATIC)
    for index, fields in enumerate(REFS):
        ref = CompactionSourceRef(**fields)
        for variant in ("SNAPSHOT", "RERUN"):
            text = wf.render_compacted_placeholder(ref, variant)
            cases.append({"case": f"render/{index}/{variant}", "kind": "render",
                          "ref": ref.model_dump(mode="json"), "variant": variant, "observed": text})
            texts.append(text)
    rng = random.Random(7)
    base = list(texts)
    for _ in range(300):
        texts.append(mutate(rng, rng.choice(base)))
    for index, text in enumerate(texts):
        cases.append({"case": f"parse/{index}", "kind": "parse", "text": text, "observed": parse_answer(text)})
    write_cases(out, cases)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
