# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A long conversation compacted by the real model as its summariser.

The window is set far below the model's (8 192 tokens) and every other turn
reads a long file, so the conversation crosses the compaction thresholds
many times. The summariser is the same model through the same provider. What
must hold: compaction ran and freed room, every turn still settled, the
prompts stayed inside the window, the calls kept their results, and a fact
the user stated in the first turn - which the summaries carry, or the kept
operator turns do - is still answered after the history was rewritten.
"""
from __future__ import annotations

import time
from typing import Any

import pytest

from protocore.contracts.tools import ToolContext
from protocore.contracts.types import MessageRole, ToolResult
from protocore.runtime.events import EventType
from protocore.runtime.loop_state import LoopState

from _harness import ReadFile, build_run, close_provider, live_rc, make_provider, texts, tool_pairs

pytestmark = pytest.mark.live

TURNS = 24
WINDOW = 8_192


class LongReadFile(ReadFile):
    """``ReadFile`` whose files are long: a numbered report of ~6 KB."""

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self._record(arguments)
        path = str(arguments.get("path", ""))
        lines = [f"{path} line {n}: measurement {n * 37 % 1000} within tolerance." for n in range(120)]
        return ToolResult(tool_call_id="", content="\n".join(lines))


def _rc() -> Any:
    return live_rc(
        model_context_window=WINDOW,
        request_context_safety_tokens=0,
        compaction_trigger_ratio=0.5,
        compaction_emergency_ratio=0.75,
        compaction_keep_recent_turns=2,
        compaction_fold_min_messages=4,
        compaction_fold_min_tokens=0,
        compaction_fold_keep_operator_turns=1,
        compaction_fold_max_spans_per_pass=4,
    )


async def test_a_long_conversation_compacted_by_the_model(provider_kind: str, live_url: str, record) -> None:
    provider = make_provider(provider_kind, live_url)
    summariser = make_provider(provider_kind, live_url, name="summariser")
    run = build_run(provider, tools=[LongReadFile()], rc=_rc(), compaction_provider=summariser)
    started = time.perf_counter()
    prompts = ["My project codename is HELIOTROPE-7. Acknowledge with 'noted'."]
    for index in range(1, TURNS - 1):
        if index % 2:
            prompts.append(f"Read reports/r{index}.txt with ReadFile and tell me the measurement on its line 5.")
        else:
            prompts.append(f"In one sentence, why does report r{index - 1} matter?")
    prompts.append("What is my project codename? Reply with the codename only.")
    try:
        for prompt in prompts:
            await run.turn(prompt)
            assert run.engine.state is LoopState.COMPLETED, (prompt, run.engine.state)
    finally:
        await close_provider(provider)
        await close_provider(summariser)
    completions = [evt.payload for evt in run.events if evt.type is EventType.COMPACTION_COMPLETED]
    prompts_seen = [
        int((evt.payload.get("tokens_used") or {}).get("input", 0))
        for evt in run.events if evt.type is EventType.MESSAGE_STOP
    ]
    uses, results = tool_pairs(run.history())
    answer = texts(run.history(), MessageRole.assistant)[-1]
    record(
        provider=provider_kind, turns=TURNS, seconds=round(time.perf_counter() - started, 1),
        compactions=len(completions),
        tier1_freed=sum(int(p.get("tier1_freed", 0) or 0) for p in completions),
        tier2_summarised=sum(int(p.get("tier2_summarised", 0) or 0) for p in completions),
        tier3_folded=sum(int(p.get("tier3_folded", 0) or 0) for p in completions),
        max_prompt_tokens=max(prompts_seen), messages=len(run.history()), answer=answer,
    )
    assert completions, "a conversation this long in this window must compact"
    assert any(int(p.get("tier2_summarised", 0) or 0) > 0 for p in completions), completions
    assert uses == results
    assert max(prompts_seen) <= WINDOW, prompts_seen
    assert "HELIOTROPE-7" in answer.upper(), answer
