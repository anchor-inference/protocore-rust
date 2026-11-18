# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A ``TimeoutError`` raised by a host provider's stream is the idle timeout.

The reference reads the provider's stream under
``asyncio.wait_for(iterator.__anext__(), timeout=...)`` and catches
``TimeoutError`` around it, so a ``TimeoutError`` the provider raises itself
(a read bounded with ``asyncio.timeout()``, a socket timeout) becomes
``LLMStreamIdleError``: a retryable timeout, retried
``llm_transient_error_retry_max_attempts`` times before the run fails. Any
other exception of the stream is a crash of the stream, not retried.
"""
from __future__ import annotations

import asyncio
import logging
from typing import Any

import pytest

from protocore import LoopConstants, Message, MessageRole, TextBlock
from protocore.contracts.llm import ILLMProvider, LLMResponse, LLMStreamEvent
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Flaky(ILLMProvider):
    """Starts an answer, then raises ``exc`` on its third event, every time."""

    def __init__(self, exc: BaseException) -> None:
        self.exc = exc
        self.calls = 0

    async def stream_with_tools(self, request: Any):
        self.calls += 1
        yield LLMStreamEvent(name="message_start", payload={})
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "partial"})
        raise self.exc

    async def complete_structured(self, request: Any, schema: Any) -> Any:
        raise NotImplementedError

    async def complete_text(self, request: Any) -> LLMResponse:
        raise NotImplementedError


def _run(exc: BaseException) -> tuple[int, str, list[str]]:
    provider = _Flaky(exc)
    rc = LoopConstants(
        model_context_window=32_000,
        llm_transient_error_retry_backoff_base_seconds=0.001,
        llm_transient_error_retry_backoff_max_seconds=0.001,
    )
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m", rc=rc),
        llm_provider=provider,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )

    async def drive() -> None:
        async for _ in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="x")])):
            pass

    asyncio.run(drive())
    return provider.calls, str(engine.state), [m.role.value for m in engine.history]


@pytest.mark.parametrize("exc", [TimeoutError("read timeout"), asyncio.TimeoutError()])
def test_a_timeout_error_of_the_stream_is_retried_as_idle(
    exc: BaseException, caplog: pytest.LogCaptureFixture
) -> None:
    with caplog.at_level(logging.WARNING, logger="protocore"):
        calls, state, roles = _run(exc)
    # The first attempt and two retries; the soft stop's wind-down asks once more.
    assert calls == 4
    assert state.endswith("failed")
    assert roles == ["user", "assistant", "assistant", "assistant", "assistant"]
    retries = [r.getMessage() for r in caplog.records if "transient_llm_error_retry" in r.getMessage()]
    assert len(retries) == 2
    assert all("error_class=llm_stream_idle" in line for line in retries)
    assert not [r for r in caplog.records if "stream_crashed" in r.getMessage()]


def test_another_exception_of_the_stream_is_not_retried() -> None:
    calls, state, roles = _run(ValueError("bad json"))
    assert calls == 1
    assert state.endswith("failed")
    assert roles == ["user", "assistant"]
