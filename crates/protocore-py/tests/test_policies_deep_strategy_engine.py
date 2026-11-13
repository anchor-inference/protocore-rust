# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``DeepStrategy`` called by the host on the wheel's engine runs the crate's plan step.

* ``prepare_turn(engine, context)`` is an async generator of the step's events:
  the plan call goes out with the plan tool forced, its args become one
  reasoning step, and the planning turn is in the engine's history;
* ``_fetch_plan_fallback(...)`` is a coroutine returning the parsed plan args,
  or ``None`` when no request of the fallback would fit.
"""
from __future__ import annotations

import inspect

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolDefinition
from protocore.runtime.events import EventType
from protocore.runtime.loop_strategies import PLAN_TOOL_NAME, DeepStrategy
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(llm: InMemoryLLMProvider, window: int = 4_096) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=window, request_context_safety_tokens=0),
            run_mode="deep",
            thinking_enabled=True,
            reasoning_effort="low",
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _read_tool() -> ToolDefinition:
    return ToolDefinition(
        name="Read",
        description="Read a file",
        parameters={"type": "object", "properties": {}},
    )


@pytest.mark.asyncio
async def test_the_plan_step_records_a_planning_turn() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_tool_call_response(
        tool_call_id="toolu_plan",
        tool_name=PLAN_TOOL_NAME,
        tool_input={"plan": ["read it"], "next_tool": "Read", "task_complete": False},
    )
    engine = _engine(llm)
    context = engine.context_manager.build_context(
        history=[Message(role=MessageRole.user, content_blocks=[TextBlock(text="plan")])],
        tools=[_read_tool()],
    )
    steps = DeepStrategy().prepare_turn(engine, context)
    assert inspect.isasyncgen(steps)
    events = [event async for event in steps]

    assert [e.type for e in events] == [EventType.REASONING_STEP]
    assert llm.calls[0].extra["forced_tool_choice"] == PLAN_TOOL_NAME
    assert any(
        m.role is MessageRole.assistant for m in engine.history
    ), "the planning turn is in the engine's history"


@pytest.mark.asyncio
async def test_the_json_fallback_returns_the_parsed_args() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_response(text='{"plan":["a"],"next_tool":"Read","task_complete":true}')
    engine = _engine(llm)
    result = await DeepStrategy()._fetch_plan_fallback(
        engine,
        [Message(role=MessageRole.user, content_blocks=[TextBlock(text="plan")])],
        ["Read"],
        False,
        max_tokens=256,
    )
    assert result is not None and result["next_tool"] == "Read"
    assert llm.calls[0].max_tokens == 256


@pytest.mark.asyncio
async def test_an_oversized_fallback_is_not_sent() -> None:
    llm = InMemoryLLMProvider()
    engine = _engine(llm, window=64)
    result = await DeepStrategy()._fetch_plan_fallback(
        engine,
        [Message(role=MessageRole.user, content_blocks=[TextBlock(text="big " * 400)])],
        ["Read"],
        False,
        max_tokens=32,
    )
    assert result is None
    assert not llm.calls
