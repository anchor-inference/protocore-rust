# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host's around handler at ``tool_execute`` on a turn the bridge drives.

The bridge runs the handler as a call of the turn and takes no other call of
the turn until it returns, so a ``next_`` that waited for the turn to run the
tool would never be answered. The dispatch refuses loudly instead of hanging;
a handler that never reaches ``next_`` is answered as before.
"""
from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.llm import LLMRequest, LLMStreamEvent
from protocore.contracts.middleware import LifecycleContext, LifecycleDecision, RegistrationKind
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import (
    HookEvent,
    Message,
    MessageRole,
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResult,
)
from protocore.hooks.manager import HookManager
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Note(Tool):
    def __init__(self) -> None:
        self.calls = 0

    @property
    def name(self) -> str:
        return "Note"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(name="Note", description="note", parameters=ToolParameterSchema(properties={}))

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self.calls += 1
        return ToolResult(tool_call_id="", content="written")


class _LLM:
    def __init__(self) -> None:
        self._turn = 0

    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:  # noqa: ARG002
        self._turn += 1
        yield LLMStreamEvent(name="message_start", payload={})
        if self._turn == 1:
            yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": "c1", "tool_name": "Note"})
            yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": "c1", "final_input": {}})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
            return
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine(tool: _Note, registry: HookManager) -> QueryEngine:
    tools = InMemoryToolRegistry()
    tools.register(tool)
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-around",
            tenant_id="tenant-test",
            session_id="sess-around",
            model_name="m",
            rc=LoopConstants(model_context_window=8_192, typed_hooks_enabled=True),
        ),
        llm_provider=_LLM(),  # type: ignore[arg-type]
        tool_registry=tools,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        lifecycle_hooks=registry,
    )


async def _drive(engine: QueryEngine) -> None:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])
    async for _ in engine.run(message):
        pass


async def test_a_host_handler_that_reaches_next_is_refused_not_left_hanging() -> None:
    registry = HookManager()

    async def _wrap(ctx: LifecycleContext, next_: Any) -> LifecycleDecision:
        await next_(ctx)
        return LifecycleDecision()

    registry.register(HookEvent.tool_execute, RegistrationKind.around, _wrap, owner="timer")
    tool = _Note()
    with pytest.raises(UnbuiltError, match="tool_execute around handler"):
        await asyncio.wait_for(_drive(_engine(tool, registry)), timeout=30)
    assert tool.calls == 0


async def test_a_host_handler_that_skips_next_still_refuses_the_call() -> None:
    registry = HookManager()

    async def _skip(ctx: LifecycleContext, next_: Any) -> LifecycleDecision:  # noqa: ARG001
        return LifecycleDecision()

    registry.register(HookEvent.tool_execute, RegistrationKind.around, _skip, owner="gate")
    tool = _Note()
    await asyncio.wait_for(_drive(_engine(tool, registry)), timeout=30)
    assert tool.calls == 0
