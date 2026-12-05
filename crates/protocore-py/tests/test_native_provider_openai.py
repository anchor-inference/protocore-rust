# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native OpenAI-compatible provider from Python, against a local fake server.

The event loop must stay free while a request is in flight: a ticker task
counts loop turns during a slow answer, and a cancelled stream must close its
connection on the server's side.
"""
from __future__ import annotations

import asyncio
import json

import pytest

pytest.importorskip("httpx")
from protocore.contracts.llm import (  # noqa: E402
    LLMContextWindowExceeded,
    LLMProviderError,
    LLMRateLimitError,
    LLMRequest,
    ProviderDeltaKind,
)
from protocore.native.openai import NativeOpenAICompatibleProvider  # noqa: E402
from protocore.providers.openai_compat import EndpointSpec  # noqa: E402

from conftest import free_loop_ticks  # noqa: E402
from test_native_provider_server import REQUEST, Server, make  # noqa: E402


async def test_complete_text_and_loop_stays_free() -> None:
    server = await make([("slow", 0.5, json.dumps({"choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 3, "completion_tokens": 1}}))])
    provider = NativeOpenAICompatibleProvider(server.spec())
    # The same ticker for the same 0.5 s on a loop nothing holds: the bound
    # follows the clock of this machine, not Linux's (free_loop_ticks).
    free = await free_loop_ticks(0.01, 0.5)
    turns = 0

    async def ticker() -> None:
        nonlocal turns
        while True:
            await asyncio.sleep(0.01)
            turns += 1

    task = asyncio.create_task(ticker())
    response = await provider.complete_text(REQUEST)
    task.cancel()
    assert response.message.text == "hi"
    assert response.usage.input_tokens == 3
    assert turns >= max(5, free // 2), f"the loop ran {turns} turns in 0.5 s of waiting, {free} when free"
    assert server.seen[0]["messages"] == [{"role": "user", "content": "hi"}]


async def test_stream_and_errors() -> None:
    events = [
        json.dumps({"choices": [{"delta": {"content": "Hel"}, "finish_reason": None}]}),
        json.dumps({"choices": [{"delta": {"content": "lo"}, "finish_reason": "stop"}]}),
        "[DONE]",
    ]
    server = await make([("sse-hang", events), ("json", 429, '{"error": {"message": "slow down"}}', {"Retry-After": "7"}), ("json", 400, '{"error": {"message": "maximum context length is 100 tokens. However, you requested 200 tokens (150 in the messages, 50 in the completion)"}}')])
    provider = NativeOpenAICompatibleProvider(server.spec())
    # The first reply hangs after [DONE]; the stream ends at [DONE] regardless.
    kinds = [d.kind async for d in provider.stream_with_tools(REQUEST)]
    assert kinds == [ProviderDeltaKind.text, ProviderDeltaKind.text, ProviderDeltaKind.usage, ProviderDeltaKind.finish]
    with pytest.raises(LLMRateLimitError) as limited:
        await provider.complete_text(REQUEST)
    assert limited.value.retryable is True
    assert limited.value.classified.retry_after_seconds == 7.0
    with pytest.raises(LLMContextWindowExceeded) as overflow:
        await provider.complete_text(REQUEST)
    assert (overflow.value.context_window, overflow.value.input_tokens, overflow.value.requested_output_tokens) == (100, 150, 50)


async def test_cancel_in_the_middle_of_a_stream_closes_the_connection() -> None:
    first = json.dumps({"choices": [{"delta": {"content": "begin"}, "finish_reason": None}]})
    server = await make([("sse-hang", [first])])
    provider = NativeOpenAICompatibleProvider(server.spec())
    got = asyncio.Event()

    async def consume() -> None:
        async for _ in provider.stream_with_tools(REQUEST):
            got.set()

    task = asyncio.create_task(consume())
    await asyncio.wait_for(got.wait(), 5)
    assert server.open == 1
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    for _ in range(100):
        if server.open == 0:
            break
        await asyncio.sleep(0.02)
    assert server.open == 0
