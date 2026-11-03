#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of token estimation and the request budget, asked of the pin.

Writes ``export/gate/golden/request_budget.jsonl``, replayed by
``crates/protocore/tests/golden_request_budget.rs``:

    python export/gate/golden_cases/request_budget.py --out <file>
    python export/gate/golden_cases/request_budget.py --check

One case per history and constants variant: ``{"case", "history", "tools",
"rc", "max_tokens", "observed": {"message_tokens", "message_digests",
"history_tokens", "history_tokens_uncalibrated", "evicted_image_tokens",
"prompt_tokens", "prompt_tokens_uncalibrated", "overhead_uncalibrated",
"frame", "key", "fit": int | {"error": text}}}``.
"""
from __future__ import annotations

import random
import sys
from pathlib import Path

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/request_budget.py", "request_budget.jsonl",
                           ["--out", "{out}"], to_file=True))

sys.path.insert(0, str(Path(__file__).resolve().parent))

from _context_golden import (  # noqa: E402
    ImageRefBlock,
    ThinkingBlock,
    ToolResultImage,
    dump_history,
    msg,
    random_transcript,
    rc_with,
    scenario_transcripts,
    write_cases,
)

from protocore.contracts.llm import LLMContextWindowExceeded, LLMRequest  # noqa: E402
from protocore.contracts.types import (  # noqa: E402
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResultBlock,
    ToolUseBlock,
)
from protocore.runtime import request_budget as rb  # noqa: E402
from protocore.runtime.context import compaction as cp  # noqa: E402
from protocore.runtime.tool_image_retention import evicted_image_tokens  # noqa: E402

OUT = Path(__file__).resolve().parents[1] / "golden" / "request_budget.jsonl"

TOOLS = [
    ToolDefinition(name="Read", description="Read a file from the workspace.",
                   parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=["path"])),
    ToolDefinition(name="Поиск", description="Ищет по рабочему каталогу — быстро.",
                   parameters=ToolParameterSchema(properties={"q": {"type": "string", "maxLength": 200}})),
]


def special_histories() -> list[tuple[str, list]]:
    img = ToolResultImage(blob_ref="blob://i", mime_type="image/png", width=4, height=4)
    rng = random.Random(3)
    history = [
        msg(0, "system", [TextBlock(text="You are a careful agent.")]),
        msg(1, "user", [TextBlock(text="Привет! 你好 {\"json\": [1, 2]} \\u0416")]),
        msg(2, "assistant", [TextBlock(text="An image:"), ImageRefBlock(blob_ref="b1", mime_type="image/jpeg")]),
        msg(2, "assistant", [ThinkingBlock(text="thinking " * 7), TextBlock(text="Calling.")],
            reasoning_content="I should read the file.",
            reasoning_items=[{"type": "reasoning", "tokens": 17}, {"type": "reasoning", "summary": ["x"]}]),
        msg(3, "assistant", [ToolUseBlock(tool_call_id="s1", name="Shot", arguments_json="{}")]),
    ]
    for k in range(9):
        history.append(msg(4 + k, "tool", [ToolResultBlock(tool_call_id=f"s{k}", content="ok " * rng.randint(0, 30),
                                                          images=[img] * rng.randint(1, 3))]))
    return [("special", history)]


RC_VARIANTS = [
    ("defaults", {}),
    ("calibrated", {"token_estimate_calibration": 1.37}),
    ("images", {"tool_result_image_keep": 2, "tool_result_image_evict_batch": 3, "token_count_image_tokens": 900}),
    ("tight", {"model_context_window": 2000, "request_context_safety_tokens": 300,
               "token_estimate_calibration": 2.5}),
]


def main() -> int:
    out = OUT
    if "--out" in sys.argv:
        out = Path(sys.argv[sys.argv.index("--out") + 1])
    histories = [(n, h) for n, h, _p in scenario_transcripts()]
    histories += [(n, h) for n, h, _p in (random_transcript(s) for s in range(8))]
    histories += special_histories()
    cases = []
    for name, history in histories:
        for index, (rc_name, overrides) in enumerate(RC_VARIANTS):
            rc = rc_with(overrides)
            tools = TOOLS if index % 2 else []
            request = LLMRequest(model="m-1", messages=history, tools=tools, max_tokens=700,
                                 extra={"cache_breakpoints": [], "reasoning_effort": "low"})
            try:
                fit: object = rb.fit_request_to_context(request, rc).max_tokens
            except LLMContextWindowExceeded as error:
                fit = {"error": str(error)}
            digests = rb.request_digests(request)
            cases.append({
                "case": f"{name}/{rc_name}",
                "history": dump_history(history) if index == 0 else None,
                "tools": [t.model_dump(mode="json") for t in tools],
                "rc": overrides,
                "max_tokens": 700,
                "observed": {
                    "message_tokens": [cp.estimate_message_tokens(m, rc) for m in history],
                    "message_digests": list(digests.messages),
                    "history_tokens": cp.estimate_history_tokens(history, rc),
                    "history_tokens_uncalibrated": cp.estimate_history_tokens_uncalibrated(history, rc),
                    "evicted_image_tokens": evicted_image_tokens(history, rc),
                    "prompt_tokens": rb.estimate_request_prompt_tokens(request, rc),
                    "prompt_tokens_uncalibrated": rb.estimate_request_prompt_tokens_uncalibrated(request, rc),
                    "overhead_uncalibrated": rb.estimate_request_overhead_tokens_uncalibrated(request, rc),
                    "frame": digests.frame,
                    "key": digests.key,
                    "fit": fit,
                },
            })
    write_cases(out, cases)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
