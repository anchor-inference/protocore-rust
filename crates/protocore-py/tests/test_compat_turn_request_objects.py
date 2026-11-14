# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The request a provider of the host is handed by a native turn.

The reference builds it as ``LLMRequest(messages=[system, *history], ...)``:
its messages are the history's own objects. The wheel hands over the
extension's request over the turn's value, its messages the objects
``engine.history`` has for them and new objects over the same allocations
for the rest; nothing is dumped and parsed on the way. What the model
records as supplied is what a request read back from its dump records.
"""
from __future__ import annotations

from collections.abc import AsyncIterator
from typing import Any

import pytest

from protocore.contracts.llm import LLMRequest, LLMStreamEvent
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Provider:
    def __init__(self) -> None:
        self.requests: list[Any] = []

    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:
        self.requests.append(request)
        yield LLMStreamEvent(name="message_start", payload={})
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine(provider: _Provider) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-req",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=64_000),
        ),
        llm_provider=provider,  # type: ignore[arg-type]
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _turn(engine: QueryEngine, text: str) -> None:
    if engine.is_terminal:
        engine.rearm()
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])
    async for _ in engine.run(message):
        pass


@pytest.mark.asyncio
async def test_the_requests_messages_are_the_historys_own_objects() -> None:
    provider = _Provider()
    engine = _engine(provider)
    held = [
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="first")], metadata={"k": 1}),
        Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="answer")]),
    ]
    engine.history.extend(held)
    await _turn(engine, "second")
    (request,) = provider.requests
    objects = list(engine.history)
    assert objects[0] is held[0] and objects[1] is held[1]
    # Every message the history holds an object for is that object; the
    # rest (the system message) are messages all the same.
    by_id = {id(m) for m in objects}
    shared = [m for m in request.messages if id(m) in by_id]
    assert shared[:2] == held and shared[0] is held[0] and shared[1] is held[1]
    assert all(isinstance(m, Message) for m in request.messages)


@pytest.mark.asyncio
async def test_the_request_reads_and_records_as_one_read_back_from_its_dump() -> None:
    provider = _Provider()
    engine = _engine(provider)
    await _turn(engine, "hello")
    (request,) = provider.requests
    again = LLMRequest.model_validate_json(request.model_dump_json())
    assert request.model_dump() == again.model_dump()
    assert request.model_fields_set == again.model_fields_set
    for mine, theirs in zip(request.messages, again.messages, strict=True):
        assert mine.model_dump() == theirs.model_dump()
    # A message no object of the host stood for records what its dump wrote.
    fresh = [m for m in request.messages if m.role == MessageRole.system]
    for message in fresh:
        assert message.model_fields_set == Message.model_validate_json(message.model_dump_json()).model_fields_set


@pytest.mark.asyncio
async def test_a_message_changed_in_place_through_the_request_reaches_the_history() -> None:
    # The reference's request holds the history's objects: a change the
    # provider makes in place is the history's change.
    class _Tagging(_Provider):
        async def stream_with_tools(self, request):  # type: ignore[no-untyped-def]
            for message in request.messages:
                if message.role == MessageRole.user:
                    message.metadata["seen_by_provider"] = True
            async for event in super().stream_with_tools(request):
                yield event

    provider = _Tagging()
    engine = _engine(provider)
    engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="first")]))
    await _turn(engine, "second")
    assert engine.history[0].metadata.get("seen_by_provider") is True


class _Counting(_Provider):
    """Marks every message of each request in place, as a cache-annotating
    provider does, after reading ``engine.history`` when told to."""

    def __init__(self, read_history: bool) -> None:
        super().__init__()
        self.read_history = read_history
        self.engine: QueryEngine | None = None
        self.identity: list[list[bool]] = []

    async def stream_with_tools(self, request):  # type: ignore[no-untyped-def]
        if self.read_history and self.engine is not None:
            held = list(self.engine.history)
            self.identity.append(
                [any(m is h for h in held) for m in request.messages if m.role != MessageRole.system]
            )
        for message in request.messages:
            message.metadata["seen"] = message.metadata.get("seen", 0) + 1
        async for event in super().stream_with_tools(request):
            yield event


@pytest.mark.asyncio
@pytest.mark.parametrize("touch", ["never", "before_the_turns", "in_the_provider"])
async def test_the_history_sees_what_each_request_changed_whoever_read_it(touch: str) -> None:
    # The reference: three turns, every message of each request marked in
    # place, give [3, 2, 2, 1, 1, None] in the history, whether or not the
    # host read engine.history before or while the provider runs.
    provider = _Counting(read_history=touch == "in_the_provider")
    engine = _engine(provider)
    provider.engine = engine
    if touch == "before_the_turns":
        _ = engine.history
    for i in range(3):
        await _turn(engine, f"q{i}")
    assert [m.metadata.get("seen") for m in engine.history_snapshot()] == [3, 2, 2, 1, 1, None]
    assert [m.metadata.get("seen") for m in engine.history] == [3, 2, 2, 1, 1, None]
    if touch == "in_the_provider":
        # Every message of the request but the system one is the history's
        # own object.
        assert provider.identity == [[True], [True] * 3, [True] * 5]
