# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native turn lets a provider's stream go when the attempt is done
with it.

A silent difference (``docs/native.md``, silent difference 15): the attempt drops its
reference to the provider's async generator at its end and never closes it
itself; Python's finalization of async generators closes it - on the loop's
next iteration or later, so the moment against the turn's later coordinates
and the consumer's own code is the loop's. What holds: the generator is read
to its end before it goes, it is closed exactly once, by the end of the loop,
and the turn's coordinates come in the pin's order around it.
"""
from __future__ import annotations

import asyncio

import pytest

from protocore.contracts.llm import LLMStreamEvent
from protocore.contracts.middleware import RegistrationKind
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import HookEvent, Message, MessageRole, TextBlock
from protocore.hooks import HookManager
from protocore.runtime import query
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(order: list) -> QueryEngine:
    class Closing(InMemoryLLMProvider):
        async def stream_with_tools(self, request):  # noqa: ANN001, ARG002 - the port's signature
            try:
                yield LLMStreamEvent(name="message_start", payload={})
                yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
                yield LLMStreamEvent(name="content_block_delta", payload={"text": "hello", "kind": "text"})
                yield LLMStreamEvent(name="content_block_stop", payload={})
                yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})
            finally:
                order.append("provider stream closed")

    registry = HookManager()
    for point in (HookEvent.response_received, HookEvent.request_error, HookEvent.turn_end,
                  HookEvent.run_finalize):
        registry.register(point, RegistrationKind.observe,
                          lambda ctx, point=point: order.append(point.value), owner="order")
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=8192, typed_hooks_enabled=True)),
        llm_provider=Closing(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        lifecycle_hooks=registry,
    )
    engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]))
    return engine


def _drive(how: str) -> list:
    order: list = []

    async def go() -> None:
        gen = query._query_raw(_engine(order))
        try:
            async for evt in gen:
                if evt.type.value == "content_block_delta" and how == "aclose":
                    await gen.aclose()
                    break
                if evt.type.value == "content_block_delta" and how == "athrow":
                    try:
                        await gen.athrow(ValueError("thrown at a yield"))
                        async for _ in gen:
                            pass
                    except ValueError:
                        pass
                    break
        finally:
            order.append("turn over")

    asyncio.run(go())
    return order


def test_a_turn_read_to_its_end_lets_the_stream_go_once_it_was_read() -> None:
    order = _drive("end")
    assert order.count("provider stream closed") == 1
    assert order.index("response_received") < order.index("provider stream closed"), order
    assert [point for point in order if point != "provider stream closed"] == [
        "response_received", "turn_end", "run_finalize", "turn over"]


@pytest.mark.parametrize("how", ["aclose", "athrow"])
def test_a_turn_left_in_the_middle_has_its_stream_closed_by_the_end_of_the_loop(how: str) -> None:
    order = _drive(how)
    assert order.count("provider stream closed") == 1
