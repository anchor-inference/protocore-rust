"""Hot functions of the history window on the pinned package: 1k and 3k messages.

Run with the pin on PYTHONPATH. Prints one JSON line per measurement:
{"impl": "reference", "fn", "messages", "best_us", "median_us", "runs"}.
The same histories are built by crates/protocore/tests/window_bench.rs.

    PYTHONPATH=<pinned checkout> <reference python> -P crates/protocore/tests/window/bench_reference.py
"""
from __future__ import annotations

import json
import statistics
import sys
import time

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolResultBlock, ToolUseBlock
from protocore.prompts import bundled_prompt_provider
from protocore.runtime.prompt_caching import apply_system_and_3
from protocore.runtime.stale_result_trim import trim_stale_results
from protocore.runtime.tool_result_split import project_result_content

RESULT_CHARS = 6000


def history(n: int) -> list[Message]:
    out = [Message(role=MessageRole.system, content_blocks=[TextBlock(text="system prompt")]),
           Message(role=MessageRole.user, content_blocks=[TextBlock(text="task")])]
    i = 0
    while len(out) < n:
        out.append(Message(role=MessageRole.assistant, content_blocks=[
            ToolUseBlock(tool_call_id=f"c{i}", name="Read", arguments_json='{"path": "f%d"}' % i)]))
        body = f"Source: file {i}\n" + ("x" * 79 + "\n") * (RESULT_CHARS // 80)
        out.append(Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id=f"c{i}", content=body)]))
        i += 1
    return out[:n]


def measure(fn, runs: int) -> tuple[float, float]:
    times = []
    for _ in range(runs):
        t = time.perf_counter()
        fn()
        times.append((time.perf_counter() - t) * 1e6)
    return min(times), statistics.median(times)


def main() -> None:
    rc = LoopConstants(tool_result_stale_trim_enabled=True)
    prompts = bundled_prompt_provider()
    for n in (1000, 3000):
        h = history(n)
        runs = 30
        view, sticky = trim_stale_results(h, rc, prompts)
        cases = {
            "apply_system_and_3": lambda: apply_system_and_3(h),
            "trim_stale_results.first": lambda: trim_stale_results(h, rc, prompts),
            "trim_stale_results.sticky": lambda: trim_stale_results(h, rc, prompts, already_trimmed=sticky),
            "project_result_content.all": lambda: [project_result_content(b.content, rc=rc)
                                                   for m in view for b in m.content_blocks
                                                   if isinstance(b, ToolResultBlock)],
        }
        for name, fn in cases.items():
            best, median = measure(fn, runs)
            print(json.dumps({"impl": "reference", "fn": name, "messages": n, "trimmed": len(sticky),
                              "best_us": round(best, 1), "median_us": round(median, 1), "runs": runs}))
    sys.stdout.flush()


if __name__ == "__main__":
    main()
