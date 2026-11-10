# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A ``tool_names_by_call_id`` the host put in its module's place.

The pin's eviction and tier 1 look the function up in their module when they
run, so a host that replaces it decides which tool a result belongs to. The
native passes ask the replacement once, with the history list, and use what it
answers.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolResultBlock, ToolUseBlock
from protocore.prompts import bundled_prompt_provider
from protocore.runtime import result_eviction
from protocore.runtime.context import compaction
from protocore.runtime.result_eviction import evict_history_for_llm
from protocore.tests_support.adapters import InMemoryBlobStore


def _history(tool: str) -> list[Message]:
    return [
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="task")]),
        Message(
            role=MessageRole.assistant,
            content_blocks=[ToolUseBlock(tool_call_id="c1", name=tool, arguments_json="{}")],
        ),
        Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id="c1", content="body")]),
    ]


def test_eviction_uses_the_names_of_a_replaced_lookup(monkeypatch: pytest.MonkeyPatch) -> None:
    rc = LoopConstants(result_eviction_enabled=True, result_eviction_tool_names=["Read"])
    history = _history("Bash")

    _, evicted = evict_history_for_llm(history, rc, bundled_prompt_provider())
    assert evicted == []

    seen: list[object] = []

    def says_read(given: object) -> dict[str, str]:
        seen.append(given)
        return {"c1": "Read"}

    monkeypatch.setattr(result_eviction, "tool_names_by_call_id", says_read)
    _, evicted = evict_history_for_llm(history, rc, bundled_prompt_provider())

    assert evicted == ["c1"]
    assert seen == [history]


@pytest.mark.asyncio
async def test_tier_one_uses_the_names_of_a_replaced_lookup(monkeypatch: pytest.MonkeyPatch) -> None:
    rc = LoopConstants(model_context_window=4_096)
    big = "X" * 6_000

    async def run(tool: str) -> str:
        history = _history(tool)
        history[2] = Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id="c1", content=big)])
        await compaction.run_tier1_truncation(
            history=history,
            blob_store=InMemoryBlobStore(),
            tenant_id="t",
            rc=rc,
            truncation_threshold_tokens=100,
            keep_recent_turns=0,
        )
        return history[2].content_blocks[0].content

    assert "Bash" in await run("Bash")
    monkeypatch.setattr(compaction, "tool_names_by_call_id", lambda history: {"c1": "Renamed"})
    assert "Renamed" in await run("Bash")
