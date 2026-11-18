# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The levels of the loggers native code writes to are read again only after a level changed.

The bridge learns a logger when a record goes to it, and a step of a turn
used to read the level of every logger it had learnt, through Python, at
every step: after the first turn that logged, each later turn paid for it.
Now a step reads them only when ``logging`` emptied a logger's cache, which
every change of a level does (``setLevel``, ``caplog.set_level``,
``logging.disable``): a level set between two turns is still the one the
next turn's records are filtered by.
"""
from __future__ import annotations

import logging
import pytest

from protocore import LoopConstants, Message, MessageRole, TextBlock, ToolContext, ToolResult, tool
from protocore.contracts.llm import LLMRequest, LLMStreamEvent
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

QUERY = "protocore.runtime.query"


@tool(name="add", description="Add two integers.")
async def _add(context: ToolContext, a: int, b: int) -> ToolResult:
    return ToolResult(tool_call_id="x", content=str(a + b))


class _Scripted:
    def __init__(self, tool_rounds: int) -> None:
        self.left = tool_rounds

    async def stream_with_tools(self, request: LLMRequest):  # noqa: ARG002
        yield LLMStreamEvent(name="message_start", payload={})
        if self.left:
            self.left -= 1
            cid = f"c{self.left}"
            yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": cid, "tool_name": "add"})
            yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": cid, "final_input": {"a": 1, "b": 2}})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
            return
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        for _ in range(20):
            yield LLMStreamEvent(name="content_block_delta", payload={"text": "word "})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


async def _turn(tool_rounds: int) -> None:
    registry = InMemoryToolRegistry()
    registry.register(_add())
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=200_000)),
        llm_provider=_Scripted(tool_rounds),  # type: ignore[arg-type]
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    async for _ in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
        pass


def _counting(monkeypatch: pytest.MonkeyPatch) -> list[str]:
    reads: list[str] = []
    original = logging.Logger.getEffectiveLevel

    def counted(self: logging.Logger) -> int:
        reads.append(self.name)
        return original(self)

    monkeypatch.setattr(logging.Logger, "getEffectiveLevel", counted)
    return reads


@pytest.mark.asyncio
async def test_a_turn_after_one_that_logged_reads_no_level(monkeypatch: pytest.MonkeyPatch) -> None:
    # A turn with tool rounds writes WARNING records (the turn's internal
    # gap): the bridge learns their loggers. A text turn after it writes
    # none, and no level changed: it reads none.
    await _turn(tool_rounds=2)
    await _turn(tool_rounds=0)
    reads = _counting(monkeypatch)
    await _turn(tool_rounds=0)
    assert reads == []


@pytest.mark.asyncio
async def test_a_level_set_between_turns_filters_the_next_turns_records(
    caplog: pytest.LogCaptureFixture,
) -> None:
    await _turn(tool_rounds=1)
    caplog.clear()
    with caplog.at_level(logging.ERROR, logger=QUERY):
        await _turn(tool_rounds=1)
        assert not [r for r in caplog.records if r.name == QUERY and r.levelno < logging.ERROR]
    caplog.clear()
    with caplog.at_level(logging.WARNING, logger=QUERY):
        await _turn(tool_rounds=1)
        assert [r for r in caplog.records if r.name == QUERY and r.levelno == logging.WARNING]


@pytest.mark.asyncio
async def test_logging_disable_and_back_is_seen_by_the_next_turn(caplog: pytest.LogCaptureFixture) -> None:
    await _turn(tool_rounds=1)
    caplog.set_level(logging.WARNING, logger=QUERY)
    logging.disable(logging.CRITICAL)
    try:
        caplog.clear()
        await _turn(tool_rounds=1)
        assert not [r for r in caplog.records if r.name == QUERY]
    finally:
        logging.disable(logging.NOTSET)
    caplog.clear()
    await _turn(tool_rounds=1)
    assert [r for r in caplog.records if r.name == QUERY and r.levelno == logging.WARNING]

