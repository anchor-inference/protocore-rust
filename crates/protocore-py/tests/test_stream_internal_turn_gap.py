# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The request after a tool round says how long the turn took to get there.

The reference logs one WARNING ``DIAG query.internal_turn_gap`` to
``protocore.runtime.query`` before each request that follows a round of tool
results (``query.py:5306-5318``) and none before the first request of a
turn.
"""
from __future__ import annotations

import logging
import re
from typing import Any

import pytest

from protocore.contracts.llm import LLMRequest, LLMStreamEvent
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import (
    Message,
    MessageRole,
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResult,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

GAP = re.compile(
    r"DIAG query\.internal_turn_gap run=run-gap tenant=tenant-gap turn=\S+ gap_ms=\d+\.\d "
    r"context_messages=(\d+) context_tools=(\d+) history_messages=(\d+)\Z"
)


class _Echo(Tool):
    name = "echo"
    definition = ToolDefinition(
        name="echo", description="echo", parameters=ToolParameterSchema(properties={"x": {"type": "string"}}, required=[])
    )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:  # noqa: ARG002
        return ToolResult(tool_call_id="tc", content="echoed")


class _Scripted:
    def __init__(self, rounds: int) -> None:
        self.rounds = rounds
        self.calls = 0

    async def stream_with_tools(self, request: LLMRequest):  # type: ignore[no-untyped-def]  # noqa: ARG002
        self.calls += 1
        yield LLMStreamEvent(name="message_start", payload={})
        if self.calls <= self.rounds:
            call_id = f"call-{self.calls}"
            yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": call_id, "tool_name": "echo"})
            yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": call_id, "final_input": {"x": "a"}})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
            return
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine(llm: _Scripted) -> QueryEngine:
    registry = InMemoryToolRegistry()
    registry.register(_Echo())
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-gap", tenant_id="tenant-gap", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=64_000),
        ),
        llm_provider=llm,  # type: ignore[arg-type]
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _turn(engine: QueryEngine) -> None:
    async for _ in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
        pass


def _gaps(caplog: pytest.LogCaptureFixture) -> list[logging.LogRecord]:
    return [
        r for r in caplog.records
        if r.name == "protocore.runtime.query" and r.getMessage().startswith("DIAG query.internal_turn_gap")
    ]


@pytest.mark.asyncio
@pytest.mark.turn_paths("consumer", "runtime")
@pytest.mark.parametrize("rounds", [0, 1, 2])
async def test_each_request_after_a_tool_round_logs_the_gap(caplog, turn_path, rounds) -> None:  # noqa: ARG001
    llm = _Scripted(rounds)
    engine = _engine(llm)
    with caplog.at_level(logging.WARNING, logger="protocore.runtime.query"):
        await _turn(engine)
    gaps = _gaps(caplog)
    assert len(gaps) == rounds, [r.getMessage() for r in gaps]
    for at, record in enumerate(gaps, start=1):
        assert record.levelno == logging.WARNING
        found = GAP.match(record.getMessage())
        assert found, record.getMessage()
        context_messages, context_tools, history = map(int, found.groups())
        # The user message, then a call and its result per round so far.
        assert history == 1 + 2 * at
        assert context_tools >= 1
        assert context_messages >= history
