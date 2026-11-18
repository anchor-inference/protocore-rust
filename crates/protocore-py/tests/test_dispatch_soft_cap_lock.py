# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The per-tool soft cap's lock, as ``_record_tool_call_soft_cap_warning`` leaves it.

The pin (``runtime/tool_dispatch.py:362-368``) takes ``cap_state.lock``, else
the run's ``tool_shared_state_lock``; when that is missing or has no
``__aenter__`` it mints an ``asyncio.Lock()``; and it stores the lock it took
as ``cap_state.lock``. The native count stores the same lock on the host's
``ToolCallSoftCapState``.
"""
from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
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


class _ReadTool(Tool):
    is_concurrent_safe = True
    is_destructive = False

    @property
    def name(self) -> str:
        return "Read"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Read",
            description="a file",
            parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=[]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:  # noqa: ARG002
        return ToolResult(tool_call_id="tc", content="text")


class _ScriptedLLM:
    def __init__(self) -> None:
        self._idx = 0

    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:  # noqa: ARG002
        self._idx += 1
        if self._idx == 1:
            events = [
                LLMStreamEvent(name="message_start", payload={}),
                LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": "c-1", "tool_name": "Read"}),
                LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": "c-1", "final_input": {"path": "a"}}),
                LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"}),
            ]
        else:
            events = [
                LLMStreamEvent(name="message_start", payload={}),
                LLMStreamEvent(name="content_block_start", payload={"kind": "text"}),
                LLMStreamEvent(name="content_block_delta", payload={"text": "done"}),
                LLMStreamEvent(name="content_block_stop", payload={}),
                LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"}),
            ]
        for ev in events:
            yield ev

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine() -> QueryEngine:
    registry = InMemoryToolRegistry()
    registry.register(_ReadTool())
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-soft-cap-lock",
            tenant_id="tenant-test",
            session_id="sess",
            model_name="m",
            rc=LoopConstants(model_context_window=8_192, tool_surface_forced_pins=("Read",)),
        ),
        llm_provider=_ScriptedLLM(),  # type: ignore[arg-type]
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _run(engine: QueryEngine) -> None:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="read a")])
    async for _ in engine.run(message):
        pass


@pytest.mark.asyncio
async def test_a_count_without_a_lock_stores_a_fresh_asyncio_lock() -> None:
    engine = _engine()
    engine.run_state.tool_call_soft_caps = {"Read": 5}
    # No shared lock on the run either: the count mints its own.
    engine.run_state.tool_shared_state_lock = None
    assert engine.run_state.tool_call_soft_cap_state.lock is None
    await _run(engine)
    assert engine.run_state.tool_call_soft_cap_state.counts == {"Read": 1}
    lock = engine.run_state.tool_call_soft_cap_state.lock
    assert type(lock) is asyncio.Lock
    assert not lock.locked()


@pytest.mark.asyncio
async def test_a_lock_that_cannot_be_awaited_is_replaced_by_a_fresh_one() -> None:
    engine = _engine()
    engine.run_state.tool_call_soft_caps = {"Read": 5}
    engine.run_state.tool_call_soft_cap_state.lock = "not a lock"
    await _run(engine)
    assert type(engine.run_state.tool_call_soft_cap_state.lock) is asyncio.Lock


@pytest.mark.asyncio
async def test_a_shared_lock_that_cannot_be_awaited_is_not_taken() -> None:
    engine = _engine()
    engine.run_state.tool_call_soft_caps = {"Read": 5}
    engine.run_state.tool_shared_state_lock = "not a lock"
    await _run(engine)
    lock = engine.run_state.tool_call_soft_cap_state.lock
    assert type(lock) is asyncio.Lock


@pytest.mark.asyncio
async def test_the_runs_shared_lock_is_the_one_stored() -> None:
    engine = _engine()
    engine.run_state.tool_call_soft_caps = {"Read": 5}
    shared = asyncio.Lock()
    engine.run_state.tool_shared_state_lock = shared
    await _run(engine)
    assert engine.run_state.tool_call_soft_cap_state.lock is shared


@pytest.mark.asyncio
async def test_no_count_no_lock() -> None:
    engine = _engine()
    engine.run_state.tool_shared_state_lock = None
    await _run(engine)
    assert engine.run_state.tool_call_soft_cap_state.lock is None
