# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The dispatch's WARNING records are the reference's, with what they carry.

* ``tool dispatch raised for tool=... call_id=...`` is logged with
  ``exc_info=True`` (``tool_dispatch.py:1970``): the record carries the tool's
  own exception, so a host's error tracker gets its traceback.
* ``DIAG query.parallel_batch.helper_replay`` is written for a call of a
  parallel batch only; a batch of delegations (``parallel_subagents``)
  replays its calls without a line.
"""
from __future__ import annotations

import asyncio
import json
import logging
from typing import Any

import pytest

from protocore import LoopConstants, Message, MessageRole, TextBlock, ToolResult
from protocore.contracts.llm import ILLMProvider, LLMResponse, LLMStreamEvent
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import ToolDefinition, ToolParameterSchema
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Provider(ILLMProvider):
    """First answer: one call of ``name`` per id; then a text answer."""

    def __init__(self, name: str, ids: list[str]) -> None:
        self.name = name
        self.ids = ids
        self.calls = 0

    async def stream_with_tools(self, request: Any):
        self.calls += 1
        yield LLMStreamEvent(name="message_start", payload={})
        if self.calls == 1:
            for cid in self.ids:
                args = {"v": cid}
                yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": cid, "tool_name": self.name})
                yield LLMStreamEvent(
                    name="tool_use_input_delta",
                    payload={"tool_call_id": cid, "partial_input_json": json.dumps(args)},
                )
                yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": cid, "final_input": args})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
            return
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    async def complete_structured(self, request: Any, schema: Any) -> Any:
        raise NotImplementedError

    async def complete_text(self, request: Any) -> LLMResponse:
        raise NotImplementedError


class _ToolError(RuntimeError):
    pass


class _Raising(Tool):
    name = "Explode"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Explode", description="raises", parameters=ToolParameterSchema(properties={"v": {"type": "string"}})
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        raise _ToolError("the tool broke")


class _Delegate(Tool):
    name = "Delegate"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Delegate", description="a child run", parameters=ToolParameterSchema(properties={"v": {"type": "string"}})
        )

    @staticmethod
    def child_run_count(arguments: dict[str, Any]) -> int:
        return 1

    @staticmethod
    def is_background_call(arguments: dict[str, Any]) -> bool:
        return False

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        return ToolResult(tool_call_id="", content=f"child said {arguments.get('v')}")


def _run(tool: Tool, ids: list[str]) -> None:
    registry = InMemoryToolRegistry()
    registry.register(tool)
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=32_000, max_concurrent_subagents=4),
        ),
        llm_provider=_Provider(tool.name, ids),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )

    async def drive() -> None:
        async for _ in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
            pass

    asyncio.run(drive())


def test_tool_dispatch_raised_carries_the_tools_exception(caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING, logger="protocore"):
        _run(_Raising(), ["c1"])
    records = [r for r in caplog.records if r.getMessage() == "tool dispatch raised for tool=Explode call_id=c1"]
    assert len(records) == 1
    record = records[0]
    assert record.name == "protocore.runtime.tool_dispatch"
    assert record.levelno == logging.WARNING
    assert record.exc_info is not None and record.exc_info[1] is not None
    assert isinstance(record.exc_info[1], _ToolError)
    assert str(record.exc_info[1]) == "the tool broke"


def test_a_delegation_batch_replays_without_a_helper_replay_line(caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING, logger="protocore"):
        _run(_Delegate(), ["d1", "d2"])
    lines = [r.getMessage() for r in caplog.records]
    assert any("parallel_subagents.entered" in line for line in lines), lines
    assert not [line for line in lines if "helper_replay" in line]
