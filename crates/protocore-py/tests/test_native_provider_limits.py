# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native provider holds a response to the body limits of ``HttpOptions``.

A server (or a proxy in front of it) that sends a body without end - a
completion that never closes, a refusal page, an event of a stream that
never reaches its blank line, a line that never reaches its newline - must
not make the client hold all of it. Past a limit the call fails with an
``LLMProviderError`` saying which limit, as a broken transfer fails, and the
rest of the body is not read: the server is left with what it could not
send.
"""
from __future__ import annotations

import asyncio
from typing import Any

import pytest

pytest.importorskip("httpx")
from protocore.contracts.llm import LLMProviderError  # noqa: E402
from protocore.native.openai import HttpOptions, NativeOpenAICompatibleProvider  # noqa: E402
from protocore.providers.openai_compat import EndpointSpec  # noqa: E402

from test_native_provider_server import REQUEST  # noqa: E402

PIECE = 64 * 1024
#: What a server may still push into the sockets' buffers after the client
#: stopped reading: the loopback buffers of the host, generously.
SOCKET_SLACK = 16 << 20


class Flood:
    """A server that sends one kind of body without end, up to ``cap`` bytes."""

    def __init__(self, kind: str, cap: int) -> None:
        self.kind = kind
        self.cap = cap
        self.sent = 0
        self.done = asyncio.Event()

    async def start(self) -> None:
        self.server = await asyncio.start_server(self.handle, "127.0.0.1", 0)
        self.port = self.server.sockets[0].getsockname()[1]

    def spec(self) -> EndpointSpec:
        return EndpointSpec(name="flood", base_url=f"http://127.0.0.1:{self.port}/v1",
                            timeout_seconds=10, connect_timeout_seconds=2)

    def _chunk(self, raw: bytes) -> bytes:
        return f"{len(raw):x}\r\n".encode() + raw + b"\r\n"

    async def handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        try:
            head = await reader.readuntil(b"\r\n\r\n")
            length = int([h.split(b":")[1] for h in head.split(b"\r\n") if h.lower().startswith(b"content-length")][0])
            await reader.readexactly(length)
            status = 500 if self.kind == "refusal" else 200
            kind = "text/event-stream" if self.kind in ("line", "event") else "application/json"
            writer.write(f"HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ntransfer-encoding: chunked\r\n\r\n".encode())
            if self.kind == "line":
                writer.write(self._chunk(b"data: "))
                piece = b"x" * PIECE
            elif self.kind == "event":
                piece = b"data: " + b"x" * (PIECE - 7) + b"\n"
            else:
                writer.write(self._chunk(b'{"error": {"message": "'))
                piece = b"x" * PIECE
            while self.sent < self.cap:
                writer.write(self._chunk(piece))
                self.sent += len(piece)
                await writer.drain()
            writer.write(b"0\r\n\r\n")
            await writer.drain()
        except (ConnectionError, asyncio.IncompleteReadError):
            pass
        finally:
            writer.close()
            self.done.set()


async def _call(kind: str, *, stream: bool, http: HttpOptions | None, cap: int) -> tuple[BaseException | None, int]:
    flood = Flood(kind, cap)
    await flood.start()
    provider = NativeOpenAICompatibleProvider(flood.spec(), **({"http": http} if http else {}))
    error: BaseException | None = None
    try:
        if stream:
            async for _ in provider.stream_with_tools(REQUEST):
                pass
        else:
            await provider.complete_text(REQUEST)
    except Exception as exc:  # noqa: BLE001 - the error is the assertion
        error = exc
    finally:
        await provider.aclose()
        await asyncio.wait_for(flood.done.wait(), 30)
        flood.server.close()
    return error, flood.sent


SMALL = {"max_response_bytes": 1 << 20, "max_error_body_bytes": 256 * 1024, "max_sse_event_bytes": 512 * 1024}


@pytest.mark.parametrize(
    ("kind", "stream", "option", "limit"),
    [
        ("line", True, "max_sse_event_bytes", SMALL["max_sse_event_bytes"]),
        ("event", True, "max_sse_event_bytes", SMALL["max_sse_event_bytes"]),
        ("body", False, "max_response_bytes", SMALL["max_response_bytes"]),
        ("refusal", False, "max_error_body_bytes", SMALL["max_error_body_bytes"]),
        ("refusal", True, "max_error_body_bytes", SMALL["max_error_body_bytes"]),
    ],
)
async def test_a_body_without_end_stops_at_its_limit(kind: str, stream: bool, option: str, limit: int) -> None:
    cap = 1 << 30  # a gibibyte the client must not read
    error, sent = await asyncio.wait_for(_call(kind, stream=stream, http=HttpOptions(**SMALL), cap=cap), 60)
    assert isinstance(error, LLMProviderError), repr(error)
    failure = error.classified
    if kind == "refusal":
        # A refusal is read to its head and classified by its status (a 503
        # of a proxy keeps its retry), not refused for its size.
        assert "HTTP 500" in str(error), str(error)[:300]
        assert failure is not None and failure.retryable is True, failure
    else:
        assert f"passed {limit} bytes (HttpOptions.{option}); the rest was not read" in str(error)
        assert failure is not None and failure.retryable is False
    # The client stopped reading: the server could not push much past the limit.
    assert sent < limit + SOCKET_SLACK, sent
    print(f"{kind} stream={stream}: the server sent {sent} bytes before the client stopped")


async def test_the_default_limit_of_an_event_holds_a_stream_without_settings() -> None:
    # 40 MiB in one line of a stream, then the end of the body: past the default
    # 16 MiB the client stops.
    error, sent = await asyncio.wait_for(_call("line", stream=True, http=None, cap=40 << 20), 60)
    assert isinstance(error, LLMProviderError), repr(error)
    assert "HttpOptions.max_sse_event_bytes" in str(error)
    assert sent < (16 << 20) + SOCKET_SLACK, sent


def test_the_defaults_and_a_limit_of_zero() -> None:
    options = HttpOptions()
    assert (options.max_response_bytes, options.max_error_body_bytes, options.max_sse_event_bytes,
            options.drain_after_done_ms) == (64 << 20, 1 << 20, 16 << 20, 5000)
    spec = EndpointSpec(name="x", base_url="http://127.0.0.1:9/v1")
    with pytest.raises(ValueError, match="the body limits of http must be positive"):
        NativeOpenAICompatibleProvider(spec, http=HttpOptions(max_sse_event_bytes=0))


async def test_an_answer_within_the_limits_is_read_as_before() -> None:
    from test_native_provider_server import make

    ok = '{"choices": [{"message": {"content": "fine"}, "finish_reason": "stop"}]}'
    server = await make([("json", 200, ok), ("sse", ['{"choices": [{"delta": {"content": "fine"}}]}'])])
    tight = HttpOptions(max_response_bytes=len(ok), max_sse_event_bytes=64)
    provider = NativeOpenAICompatibleProvider(server.spec(), http=tight)
    try:
        answer: Any = await provider.complete_text(REQUEST)
        assert "fine" in str(answer)
        deltas = [d async for d in provider.stream_with_tools(REQUEST)]
        assert deltas
    finally:
        await provider.aclose()
        server.server.close()


async def test_the_body_after_done_is_read_for_a_bounded_time() -> None:
    # After [DONE] the server trickles a byte every 50 ms and never ends the
    # body: within the read timeout and far below 64 KiB, so only the drain's
    # own time bound closes the connection.
    closed: asyncio.Future[float] = asyncio.get_running_loop().create_future()
    loop = asyncio.get_running_loop()

    async def handle(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        head = await reader.readuntil(b"\r\n\r\n")
        length = int([h.split(b":")[1] for h in head.split(b"\r\n") if h.lower().startswith(b"content-length")][0])
        await reader.readexactly(length)
        writer.write(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
        for event in ('{"choices": [{"delta": {"content": "hi"}}]}', "[DONE]"):
            raw = f"data: {event}\n\n".encode()
            writer.write(f"{len(raw):x}\r\n".encode() + raw + b"\r\n")
        await writer.drain()
        done_at = loop.time()
        try:
            for _ in range(400):  # 20 s at most
                await asyncio.sleep(0.05)
                writer.write(b"1\r\n:\r\n")
                await writer.drain()
                if reader.at_eof():
                    break
            data = await asyncio.wait_for(reader.read(1), 0.01)
            if data == b"":
                raise ConnectionError
        except (ConnectionError, asyncio.TimeoutError):
            pass
        if not closed.done():
            closed.set_result(loop.time() - done_at)
        writer.close()

    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    spec = EndpointSpec(name="trickle", base_url=f"http://127.0.0.1:{port}/v1", timeout_seconds=10, connect_timeout_seconds=2)
    provider = NativeOpenAICompatibleProvider(spec, http=HttpOptions(drain_after_done_ms=300))
    try:
        deltas = [d async for d in provider.stream_with_tools(REQUEST)]
        assert deltas
        held = await asyncio.wait_for(closed, 30)
    finally:
        await provider.aclose()
        server.close()
    assert 0.2 < held < 5, held
