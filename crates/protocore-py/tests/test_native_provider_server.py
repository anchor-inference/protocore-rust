# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A fake chat-completions server on a local socket, shared by the native provider's tests.

Replies are scripted per request, in order, the last one repeating:

* ``("json", status, body[, headers])``
* ``("sse", [event, ...])``: the events, ``[DONE]`` and the end of the body
* ``("sse-hang", [event, ...])``: the events, then silence on an open connection
* ``("sse-abort", [event, ...])``: the events, then the connection is cut mid-body
* ``("slow", seconds, body)``: a JSON answer after a pause
* ``("silent",)``: the request is read and never answered

A connection is kept alive after a reply sent whole and serves the next
request (``make(..., keep_alive=False)``: one request per connection, as
``connection: close``), so the provider's pool reuses connections as it does
against a model server. ``connections`` counts the connections accepted.
"""
from __future__ import annotations

import asyncio
import json
from typing import Any

from protocore.contracts.llm import LLMRequest
from protocore.providers.openai_compat import EndpointSpec

REQUEST = LLMRequest.model_validate({"model": "m", "messages": [{"role": "user", "content_blocks": [{"kind": "text", "text": "hi"}]}]})


class Server:
    def __init__(self, replies: list[Any], *, keep_alive: bool = True) -> None:
        self.replies = replies
        self.keep_alive = keep_alive
        self.connections = 0
        self.seen: list[dict[str, str]] = []
        self.open = 0
        self.closed = asyncio.Event()
        #: When set, an ``sse-abort`` reply cuts the connection only once this event is set.
        self.cut: asyncio.Event | None = None

    async def start(self) -> None:
        self.server = await asyncio.start_server(self.handle, "127.0.0.1", 0)
        self.port = self.server.sockets[0].getsockname()[1]

    def spec(self, **kw: Any) -> EndpointSpec:
        return EndpointSpec(name="fake", base_url=f"http://127.0.0.1:{self.port}/v1", timeout_seconds=5, connect_timeout_seconds=2, **kw)

    async def handle(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self.open += 1
        self.connections += 1
        try:
            while await self._one(reader, writer) and self.keep_alive:
                pass
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            writer.close()
            self.open -= 1
            self.closed.set()

    async def _one(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> bool:
        """Serve one request; ``True`` when the connection may serve another."""
        head = await reader.readuntil(b"\r\n\r\n")
        length = int([h.split(b":")[1] for h in head.split(b"\r\n") if h.lower().startswith(b"content-length")][0])
        body = await reader.readexactly(length)
        self.seen.append(json.loads(body))
        reply = self.replies[min(len(self.seen) - 1, len(self.replies) - 1)]
        kind = reply[0]
        connection = "keep-alive" if self.keep_alive else "close"
        if kind == "json":
            raw = reply[2].encode()
            extra = "".join(f"{k}: {v}\r\n" for k, v in reply[3].items()) if len(reply) > 3 else ""
            writer.write(f"HTTP/1.1 {reply[1]} X\r\ncontent-length: {len(raw)}\r\n{extra}connection: {connection}\r\n\r\n".encode() + raw)
        elif kind == "sse-hang":
            writer.write(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            for event in reply[1]:
                raw = f"data: {event}\n\n".encode()
                writer.write(f"{len(raw):x}\r\n".encode() + raw + b"\r\n")
            await writer.drain()
            await reader.read()
            return False
        elif kind == "sse":
            writer.write(f"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: {connection}\r\n\r\n".encode())
            for event in [*reply[1], "[DONE]"]:
                raw = f"data: {event}\n\n".encode()
                writer.write(f"{len(raw):x}\r\n".encode() + raw + b"\r\n")
            writer.write(b"0\r\n\r\n")
        elif kind == "sse-abort":
            writer.write(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
            for event in reply[1]:
                raw = f"data: {event}\n\n".encode()
                writer.write(f"{len(raw):x}\r\n".encode() + raw + b"\r\n")
            await writer.drain()
            if self.cut is not None:
                await self.cut.wait()
            writer.transport.abort()
            return False
        elif kind == "silent":
            await reader.read()
            return False
        elif kind == "slow":
            await asyncio.sleep(reply[1])
            raw = reply[2].encode()
            writer.write(f"HTTP/1.1 200 X\r\ncontent-length: {len(raw)}\r\nconnection: {connection}\r\n\r\n".encode() + raw)
        await writer.drain()
        return True


async def make(replies: list[Any], *, keep_alive: bool = True) -> Server:
    server = Server(replies, keep_alive=keep_alive)
    await server.start()
    return server


