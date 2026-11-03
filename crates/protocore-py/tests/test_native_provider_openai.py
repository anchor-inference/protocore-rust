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
from typing import Any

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

REQUEST = LLMRequest.model_validate({"model": "m", "messages": [{"role": "user", "content_blocks": [{"kind": "text", "text": "hi"}]}]})


class Server:
    def __init__(self, replies: list[Any]) -> None:
        self.replies = replies
        self.seen: list[dict[str, str]] = []
        self.open = 0
        self.closed = asyncio.Event()

    async def start(self) -> None:
        self.server = await asyncio.start_server(self.handle, "127.0.0.1", 0)
        self.port = self.server.sockets[0].getsockname()[1]

    def spec(self, **kw: Any) -> EndpointSpec:
        return EndpointSpec(name="fake", base_url=f"http://127.0.0.1:{self.port}/v1", timeout_seconds=5, connect_timeout_seconds=2, **kw)

    async def handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self.open += 1
        try:
            head = await reader.readuntil(b"\r\n\r\n")
            length = int([h.split(b":")[1] for h in head.split(b"\r\n") if h.lower().startswith(b"content-length")][0])
            body = await reader.readexactly(length)
            self.seen.append(json.loads(body))
            reply = self.replies[min(len(self.seen) - 1, len(self.replies) - 1)]
            kind = reply[0]
            if kind == "json":
                raw = reply[2].encode()
                extra = "".join(f"{k}: {v}\r\n" for k, v in reply[3].items()) if len(reply) > 3 else ""
                writer.write(f"HTTP/1.1 {reply[1]} X\r\ncontent-length: {len(raw)}\r\n{extra}connection: close\r\n\r\n".encode() + raw)
            elif kind == "sse-hang":
                writer.write(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
                for event in reply[1]:
                    raw = f"data: {event}\n\n".encode()
                    writer.write(f"{len(raw):x}\r\n".encode() + raw + b"\r\n")
                await writer.drain()
                await reader.read()
            elif kind == "slow":
                await asyncio.sleep(reply[1])
                raw = reply[2].encode()
                writer.write(f"HTTP/1.1 200 X\r\ncontent-length: {len(raw)}\r\nconnection: close\r\n\r\n".encode() + raw)
            await writer.drain()
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            writer.close()
            self.open -= 1
            self.closed.set()


async def make(replies: list[Any]) -> Server:
    server = Server(replies)
    await server.start()
    return server


async def test_complete_text_and_loop_stays_free() -> None:
    server = await make([("slow", 0.5, json.dumps({"choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 3, "completion_tokens": 1}}))])
    provider = NativeOpenAICompatibleProvider(server.spec())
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
    assert turns >= 30, f"the loop ran {turns} turns in 0.5 s of waiting"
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


def test_callbacks_are_refused() -> None:
    spec = EndpointSpec(name="fake", base_url="http://127.0.0.1:1/v1")
    with pytest.raises(ValueError, match="on_usage"):
        NativeOpenAICompatibleProvider(spec, on_usage=lambda *_: None)
    assert LLMProviderError  # the import is the check that the facade has the class
