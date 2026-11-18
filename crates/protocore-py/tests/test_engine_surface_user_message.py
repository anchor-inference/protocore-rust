# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The message ``engine.run(msg)`` admits is ``msg`` itself.

The pin appends the caller's object (``self.history.append(initial_message)``,
``query_engine.py``): the history and the provider's request hold that very
object, and a change made to it in place - by the provider, by the host - is
what the history holds next.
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


class _LLM:
    """Answers with prose; keeps every request and marks the user's message."""

    def __init__(self) -> None:
        self.requests: list[LLMRequest] = []

    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:
        self.requests.append(request)
        last = request.messages[-1]
        if last.role is MessageRole.user:
            last.metadata["seen_by_provider"] = True
        for name, payload in [
            ("message_start", {}),
            ("content_block_start", {"kind": "text"}),
            ("content_block_delta", {"text": "done"}),
            ("content_block_stop", {}),
            ("message_stop", {"stop_reason": "end_turn"}),
        ]:
            yield LLMStreamEvent(name=name, payload=payload)

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine(llm: Any) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-user-message", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=8_192),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _run(engine: QueryEngine, message: Message) -> None:
    async for _ in engine.run(message):
        pass


@pytest.mark.asyncio
async def test_the_history_and_the_request_hold_the_object_run_was_given() -> None:
    llm = _LLM()
    engine = _engine(llm)
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])
    await _run(engine, message)
    users = [m for m in engine.history if m.role is MessageRole.user]
    assert len(users) == 1 and users[0] is message
    assert llm.requests[0].messages[-1] is message
    # What the provider changed in place is the history's message.
    assert message.metadata.get("seen_by_provider") is True
    assert users[0].metadata.get("seen_by_provider") is True


@pytest.mark.asyncio
async def test_a_change_the_host_makes_to_the_message_after_the_run_is_the_historys() -> None:
    engine = _engine(_LLM())
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])
    await _run(engine, message)
    message.metadata["later"] = 1
    (user,) = [m for m in engine.history if m.role is MessageRole.user]
    assert user is message
    assert user.metadata["later"] == 1
