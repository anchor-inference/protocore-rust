# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``correctness_bind.lifecycle_registry`` replaced by the host, on the wheel's engine.

A direct ``fire_lifecycle(engine, ...)`` calls the replacement by its module
name, as the pin does. The native turn reads the engine's registry itself, so
a turn opened while the function is replaced is refused rather than run
without calling it.
"""
from __future__ import annotations

from collections.abc import AsyncIterator
from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.llm import LLMRequest, LLMStreamEvent
from protocore.contracts.middleware import LifecycleOutcome, LifecycleVerdict
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import HookEvent, Message, MessageRole, TextBlock
from protocore.runtime import correctness_bind
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _LLM:
    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:  # noqa: ARG002
        for name, payload in [
            ("message_start", {}),
            ("content_block_start", {"kind": "text"}),
            ("content_block_delta", {"text": "done"}),
            ("content_block_stop", {}),
            ("message_stop", {"stop_reason": "end_turn"}),
        ]:
            yield LLMStreamEvent(name=name, payload=payload)

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return 1


class _Registry:
    def __init__(self) -> None:
        self.contexts: list[Any] = []

    def registrations(self, point: Any) -> list[Any]:  # noqa: ARG002
        return [object()]

    async def dispatch(self, ctx: Any) -> LifecycleOutcome:
        self.contexts.append(ctx)
        return LifecycleOutcome(verdict=LifecycleVerdict.allow, payload=ctx.payload)


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-registry", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=8_192),
        ),
        llm_provider=_LLM(),  # type: ignore[arg-type]
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


@pytest.mark.asyncio
async def test_fire_lifecycle_on_the_wheels_engine_asks_the_replacement(monkeypatch: pytest.MonkeyPatch) -> None:
    engine = _engine()
    registry = _Registry()
    asked: list[Any] = []

    def replaced(owner: Any) -> Any:
        asked.append(owner)
        return registry

    monkeypatch.setattr(correctness_bind, "lifecycle_registry", replaced)
    outcome, event = await correctness_bind.fire_lifecycle(engine, HookEvent.pre_tool_use, {"k": 1})
    assert asked == [engine]
    assert [ctx.run_id for ctx in registry.contexts] == ["run-registry"]
    assert outcome.allowed
    assert event is not None and event.payload == {"hook": "pre_tool_use", "decision": "allow"}


@pytest.mark.asyncio
async def test_without_a_replacement_the_wheels_engine_fires_natively() -> None:
    outcome, event = await correctness_bind.fire_lifecycle(_engine(), HookEvent.pre_tool_use, {"k": 1})
    assert outcome.allowed and outcome.payload == {"k": 1}
    assert event is None


@pytest.mark.asyncio
async def test_a_turn_opened_while_the_registry_is_replaced_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(correctness_bind, "lifecycle_registry", lambda engine: None)
    engine = _engine()
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    with pytest.raises(UnbuiltError, match=r"lifecycle_registry"):
        async for _ in engine.run(message):
            pass
