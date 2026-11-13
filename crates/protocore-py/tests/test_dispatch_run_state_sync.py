# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The run's state a host's tool sees is the one the native dispatch keeps.

A call of a host's tool is handed the host's object of the run state; what
the dispatch wrote into its own handle since the last write-back reaches
that object before the call, and what the tool changed reaches the handle
after it, whether it returned or raised.
"""
from __future__ import annotations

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
    ToolResultBlock,
    ToolUseBlock,
)
from protocore.runtime.events import EventType
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _PathTool(Tool):
    def __init__(self, name: str, *, preconditions: list[str] | None = None, raises: bool = False) -> None:
        self._name = name
        self._preconditions = preconditions
        self._raises = raises
        self.calls: list[dict[str, Any]] = []
        self.seen: list[set[str]] = []

    @property
    def name(self) -> str:
        return self._name

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name=self._name,
            description=f"{self._name} a file",
            parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=[]),
            preconditions=self._preconditions,
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self.calls.append(dict(arguments))
        state = context.run_state
        if state is not None:
            self.seen.append(set(state.satisfied_preconditions))
        if self._raises:
            assert state is not None
            state.satisfied_preconditions = set(state.satisfied_preconditions) | {"WrittenByTheTool"}
            raise RuntimeError("the tool failed after writing the run state")
        return ToolResult(tool_call_id="tc", content=f"{self._name} {arguments.get('path')} ok")


def _tool_call(call_id: str, name: str, path: str) -> list[LLMStreamEvent]:
    return [
        LLMStreamEvent(name="message_start", payload={}),
        LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": call_id, "tool_name": name}),
        LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": call_id, "final_input": {"path": path}}),
        LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"}),
    ]


def _prose(text: str) -> list[LLMStreamEvent]:
    return [
        LLMStreamEvent(name="message_start", payload={}),
        LLMStreamEvent(name="content_block_start", payload={"kind": "text"}),
        LLMStreamEvent(name="content_block_delta", payload={"text": text}),
        LLMStreamEvent(name="content_block_stop", payload={}),
        LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"}),
    ]


class _ScriptedLLM:
    def __init__(self, scripts: list[list[LLMStreamEvent]]) -> None:
        self._scripts = scripts
        self._idx = 0

    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:  # noqa: ARG002
        idx = min(self._idx, len(self._scripts) - 1)
        self._idx += 1
        for ev in self._scripts[idx]:
            yield ev

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine(llm: _ScriptedLLM, tools: list[Tool], *, rc: LoopConstants | None = None) -> QueryEngine:
    registry = InMemoryToolRegistry()
    for tool in tools:
        registry.register(tool)
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-sync",
            tenant_id="tenant-test",
            session_id="sess-sync",
            model_name="m",
            rc=rc or LoopConstants(model_context_window=8_192, tool_preconditions_enabled=True),
        ),
        llm_provider=llm,  # type: ignore[arg-type]
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _run(engine: QueryEngine, text: str) -> list[Any]:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])
    return [evt async for evt in engine.run(message)]


def _tool_results(events: list[Any]) -> list[tuple[str, bool]]:
    return [
        (evt.payload["tool_call_id"], bool(evt.payload["success"]))
        for evt in events
        if evt.type == EventType.TOOL_RESULT
    ]


@pytest.mark.asyncio
async def test_a_redrive_keeps_what_the_history_satisfied_across_a_later_call() -> None:
    """``Read(b)`` in the history, then ``Read(a)``, then ``Edit(b)``: the
    edit finds ``Read:b`` satisfied, as on the one object of the reference."""
    read = _PathTool("Read")
    edit = _PathTool("Edit", preconditions=["Read:{path}"])
    llm = _ScriptedLLM([_tool_call("c-a", "Read", "a"), _tool_call("c-edit", "Edit", "b"), _prose("done")])
    engine = _engine(llm, [read, edit])
    engine.history.extend(
        [
            Message(role=MessageRole.user, content_blocks=[TextBlock(text="read b")]),
            Message(
                role=MessageRole.assistant,
                content_blocks=[ToolUseBlock(tool_call_id="c-b", name="Read", arguments_json='{"path": "b"}')],
            ),
            Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id="c-b", content="ok")]),
        ]
    )
    events = await _run(engine, "now edit b")
    assert _tool_results(events) == [("c-a", True), ("c-edit", True)]
    assert edit.calls == [{"path": "b"}]
    # The tool reads, on its context, the set the dispatch rehydrated.
    assert {"Read", "Read:b"} <= read.seen[0]
    assert {"Read", "Read:a", "Read:b"} <= edit.seen[0]
    assert {"Read", "Read:a", "Read:b"} <= engine.run_state.satisfied_preconditions


@pytest.mark.asyncio
async def test_a_tool_that_raised_keeps_what_it_wrote_on_the_run_state() -> None:
    failing = _PathTool("Write", raises=True)
    llm = _ScriptedLLM([_tool_call("c-w", "Write", "x"), _prose("done")])
    engine = _engine(llm, [failing])
    events = await _run(engine, "write x")
    assert _tool_results(events) == [("c-w", False)]
    assert "WrittenByTheTool" in engine.run_state.satisfied_preconditions
