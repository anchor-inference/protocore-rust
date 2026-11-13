# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A ``DeepStrategy`` subclass that replaces a step of the plan.

The reference's ``prepare_turn`` reaches every step of the plan through
``self`` (``_fetch_plan``, ``_reasoning_step_payload``, ``_append_plan_turn``
and what ``_fetch_plan`` calls). On the native engine the plan step is the
crate's, which would run its own steps and never the subclass's: a replaced
step is refused loudly when the step opens, before the provider is asked.
"""
from __future__ import annotations

from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolDefinition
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

STEPS = (
    "_fetch_plan",
    "_fetch_plan_fallback",
    "_record_plan_usage",
    "_validated_plan_args",
    "_reasoning_step_payload",
    "_append_plan_turn",
    "_plan_turn_reasoning",
)


def _engine_and_context() -> tuple[QueryEngine, InMemoryLLMProvider, Any]:
    llm = InMemoryLLMProvider()
    llm.queue_tool_call_response(
        tool_call_id="p",
        tool_name=PLAN_TOOL_NAME,
        tool_input={"plan": ["x"], "next_tool": "Read", "task_complete": False},
    )
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m", rc=LoopConstants(), run_mode="deep"
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    context = engine.context_manager.build_context(
        history=[Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])],
        tools=[ToolDefinition(name="Read", description="r", parameters={"type": "object", "properties": {}})],
    )
    return engine, llm, context


@pytest.mark.parametrize("step", STEPS)
@pytest.mark.asyncio
async def test_a_subclass_that_replaces_a_plan_step_is_refused_before_the_provider_is_asked(step: str) -> None:
    def replaced(self: Any, *args: Any, **kwargs: Any) -> None:  # noqa: ARG001
        pytest.fail("the native plan step does not call a replaced step")

    Mine = type("Mine", (DeepStrategy,), {step: replaced})
    engine, llm, context = _engine_and_context()
    with pytest.raises(UnbuiltError, match=step):
        [e async for e in Mine().prepare_turn(engine, context)]
    assert len(llm.calls) == 0


@pytest.mark.asyncio
async def test_a_step_replaced_on_the_instance_is_refused() -> None:
    engine, llm, context = _engine_and_context()
    strategy = type("Mine", (DeepStrategy,), {})()
    strategy._fetch_plan = lambda *a, **k: None  # type: ignore[method-assign]
    with pytest.raises(UnbuiltError, match="_fetch_plan"):
        [e async for e in strategy.prepare_turn(engine, context)]
    assert len(llm.calls) == 0


@pytest.mark.asyncio
async def test_a_subclass_that_replaces_nothing_of_the_plan_runs_the_native_step() -> None:
    class Counting(DeepStrategy):
        opened = 0

        def prepare_turn(self, engine: Any, context: Any) -> Any:
            type(self).opened += 1
            return super().prepare_turn(engine, context)

    engine, llm, context = _engine_and_context()
    events = [e async for e in Counting().prepare_turn(engine, context)]
    assert Counting.opened == 1
    assert len(llm.calls) == 1
    assert [e.type.value for e in events] == ["reasoning_step"]


@pytest.mark.asyncio
async def test_the_fallback_refuses_a_replaced_validation() -> None:
    class Mine(DeepStrategy):
        @staticmethod
        def _validated_plan_args(*args: Any, **kwargs: Any) -> None:  # noqa: ARG004
            return None

    engine, _llm, context = _engine_and_context()
    with pytest.raises(UnbuiltError, match="_validated_plan_args"):
        await Mine()._fetch_plan_fallback(engine, list(context.messages), ["Read"], False, max_tokens=64)
