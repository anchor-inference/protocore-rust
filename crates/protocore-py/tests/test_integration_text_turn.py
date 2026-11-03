# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A text turn without tools through ``async for`` on the wheel: the native
drive, the reference's events and history, and the history the host built in
Python sized as it was appended."""

from __future__ import annotations

import asyncio
import inspect

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(**rc) -> tuple[QueryEngine, InMemoryLLMProvider]:
    llm = InMemoryLLMProvider()
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="bench-key",
            rc=LoopConstants(**rc),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    return engine, llm


def _user(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


async def test_a_text_turn_runs_natively_through_async_for() -> None:
    engine, llm = _engine()
    llm.queue_response(text="hi there")
    before = rs.runtime_info()
    gen = engine.run(_user("hello"))
    assert inspect.isasyncgen(gen)
    events = []
    async for event in gen:
        assert engine._current_turn_task is asyncio.current_task()
        events.append(event)
    after = rs.runtime_info()
    assert after["drives_native"] == before["drives_native"] + 1
    assert after["drives_total"] == before["drives_total"] + 1
    kinds = [event.type.value for event in events]
    # The reference's sequence, less ``tool_surface_advertised`` (the stream's).
    assert kinds == [
        "state_changed",
        "hook_fired",
        "message_start",
        "content_block_start",
        "content_block_delta",
        "content_block_stop",
        "message_stop",
    ]
    stop = events[-1].payload
    assert stop["stop_reason"] == "end_turn"
    assert stop["outcome"] == "completed"
    assert stop["has_final_answer"] is True
    assert str(engine.state) in ("completed", "LoopState.COMPLETED")
    assert [m.role.value for m in engine.history] == ["user", "assistant"]
    assert engine.history[-1].content_blocks[0].text == "hi there"
    assert engine._current_turn_task is None


async def test_a_long_history_built_in_python_is_sized_as_it_is_appended() -> None:
    engine, llm = _engine(model_context_window=4_000_000)
    for i in range(3000):
        role = MessageRole.user if i % 2 == 0 else MessageRole.assistant
        engine.history.append(Message(role=role, content_blocks=[TextBlock(text=f"m{i} " + "x" * 400)]))
    llm.queue_response(text="done")
    async for _ in engine.run(_user("go")):
        pass
    assert len(engine.history) == 3002
    assert engine.history[-1].content_blocks[0].text == "done"


async def test_a_host_provider_error_reaches_the_terminal_with_its_verdict() -> None:
    from protocore.contracts.llm import LLMProviderError, ProviderFailure, ProviderFailureReason

    class Failing(InMemoryLLMProvider):
        async def stream_with_tools(self, request):  # type: ignore[override]
            raise LLMProviderError(
                "bad gateway",
                retryable=False,
                classified=ProviderFailure(reason=ProviderFailureReason.auth, retryable=False),
            )
            yield  # pragma: no cover

    engine, _ = _engine()
    engine.llm = Failing()
    events = [event async for event in engine.run(_user("hello"))]
    error, stop = events[-2], events[-1]
    # The pin's payloads for the same provider error.
    assert error.payload == {
        "kind": "llm_provider_error",
        "message": "bad gateway",
        "classified_reason": "auth",
        "retryable": False,
        "should_fallback": False,
    }
    assert stop.payload["outcome"] == "failed"
    assert stop.payload["cause"] == {
        "kind": "llm_provider_error",
        "detail": "bad gateway",
        "failure": {
            "reason": "auth",
            "retryable": False,
            "should_fallback": False,
            "retry_after_seconds": None,
            "provider_message": "",
        },
    }
    assert stop.payload["recoverable_after"] is None
