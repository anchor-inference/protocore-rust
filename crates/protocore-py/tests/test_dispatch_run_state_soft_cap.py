# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The run state's soft cap across two dispatches of one engine, and a run
state the dispatch cannot read in.

The reference keeps one object: two calls of a capped tool count two, however
their steps interleave. The native dispatch reads the host's object into its
handle when a call starts and writes it back when the call ends; a call that
starts while another has counted but not yet written back must not take the
count back. And a host object the dispatch cannot read stops the dispatch
with the error, rather than the call running on state the host never had.
"""
from __future__ import annotations

from typing import Any

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import ToolCall, ToolDefinition, ToolParameterSchema, ToolResult
from protocore.runtime.events import EventType
from protocore.runtime.query import _dispatch_tool
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Read(Tool):
    @property
    def name(self) -> str:
        return "Read"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Read",
            description="Read a file",
            parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=[]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        return ToolResult(tool_call_id="tc", content=f"read {arguments.get('path')}")


def _engine() -> QueryEngine:
    registry = InMemoryToolRegistry()
    registry.register(_Read())
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m", rc=LoopConstants()),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.run_state.tool_call_soft_caps = {"Read": 10}
    return engine


@pytest.mark.asyncio
async def test_a_dispatch_started_between_a_count_and_its_write_back_keeps_the_count() -> None:
    engine = _engine()
    first = _dispatch_tool(engine, ToolCall(id="a", name="Read", arguments={"path": "a"}))
    # The first call ran its tool and counted it; its write-back is still ahead.
    async for event in first:
        if event.type is EventType.TOOL_RESULT:
            break
    second = [e async for e in _dispatch_tool(engine, ToolCall(id="b", name="Read", arguments={"path": "b"}))]
    assert any(e.type is EventType.TOOL_RESULT for e in second)
    async for _ in first:
        pass
    assert dict(engine.run_state.tool_call_soft_cap_state.counts) == {"Read": 2}


@pytest.mark.asyncio
async def test_a_count_the_host_resets_between_dispatches_is_taken() -> None:
    engine = _engine()
    [e async for e in _dispatch_tool(engine, ToolCall(id="a", name="Read", arguments={"path": "a"}))]
    assert dict(engine.run_state.tool_call_soft_cap_state.counts) == {"Read": 1}
    engine.run_state.tool_call_soft_cap_state.counts.clear()
    [e async for e in _dispatch_tool(engine, ToolCall(id="b", name="Read", arguments={"path": "b"}))]
    assert dict(engine.run_state.tool_call_soft_cap_state.counts) == {"Read": 1}


@pytest.mark.asyncio
async def test_a_run_state_the_dispatch_cannot_read_in_stops_the_dispatch() -> None:
    engine = _engine()
    # A warning that is not a mapping cannot be read into the native state.
    engine.run_state.tool_call_soft_cap_state.warnings.append(object())
    with pytest.raises(ValueError, match="unsupported type"):
        [e async for e in _dispatch_tool(engine, ToolCall(id="a", name="Read", arguments={"path": "a"}))]
