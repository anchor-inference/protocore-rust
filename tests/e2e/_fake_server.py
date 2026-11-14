# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An OpenAI-compatible chat-completions server on a real socket, in-process.

It runs on its own thread with its own event loop, so a provider under test
reaches it over TCP exactly as it reaches a model server, and nothing the
loop under test does (or fails to do) can stall the server.

Each request takes the next scripted :class:`Reply`; with the script empty it
gets ``default`` (a short answer, or a call of a tool on every
``tool_every``-th request). The failure kinds are the ones a real endpoint
produces: an HTTP status with a body and headers, a connection closed before
the status line or in the middle of the stream, silence before the first
byte, a stream with a line that is not JSON, and an empty body.
"""
from __future__ import annotations

import asyncio
import collections
import json
import socket
import threading
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any

from aiohttp import web


@dataclass
class Reply:
    #: ``text``, ``tool``, ``status``, ``drop_before``, ``drop_mid``,
    #: ``silence``, ``broken_sse``, ``empty``, ``empty_stream``, ``slow_text``.
    kind: str = "text"
    text: str = "ok"
    tool: str = "Calc"
    arguments: dict[str, Any] = field(default_factory=lambda: {"expression": "1+1"})
    status: int = 200
    headers: dict[str, str] = field(default_factory=dict)
    body: str = ""
    #: ``silence``: how long nothing is sent; ``slow_text``: the pause per delta.
    seconds: float = 0.0
    #: ``slow_text``: how many deltas.
    deltas: int = 1


def _chunk(delta: dict[str, Any], finish: str | None = None) -> bytes:
    payload = {
        "id": "chatcmpl-fake",
        "object": "chat.completion.chunk",
        "model": "fake",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    }
    return f"data: {json.dumps(payload)}\n\n".encode()


def _usage(prompt: int, completion: int) -> bytes:
    payload = {
        "id": "chatcmpl-fake",
        "object": "chat.completion.chunk",
        "model": "fake",
        "choices": [],
        "usage": {"prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": prompt + completion},
    }
    return f"data: {json.dumps(payload)}\n\n".encode()


DONE = b"data: [DONE]\n\n"


class _Dropped(Exception):
    """The server cut the connection on purpose (not the client going away)."""


class FakeOpenAIServer:
    """``with FakeOpenAIServer() as server: server.base_url``."""

    def __init__(
        self,
        *,
        default: Callable[[int, dict[str, Any]], Reply] | None = None,
        tool_every: int = 0,
        keep_bodies: int | None = None,
    ) -> None:
        self.script: list[Reply] = []
        #: The request bodies, the last ``keep_bodies`` of them when bounded (a
        #: soak must not measure the server's own record of what it was sent).
        self.bodies: collections.deque[dict[str, Any]] = collections.deque(maxlen=keep_bodies)
        self._count = 0
        self.statuses: list[str] = []
        #: Streams the client went away from before their end.
        self.aborted = 0
        #: Streams written to their end.
        self.finished = 0
        self._default = default
        self._tool_every = tool_every
        self._lock = threading.Lock()
        self._loop: asyncio.AbstractEventLoop | None = None
        self._thread: threading.Thread | None = None
        self._runner: web.AppRunner | None = None
        self._ready = threading.Event()
        self._sock = socket.socket()
        self._sock.bind(("127.0.0.1", 0))
        self.port = self._sock.getsockname()[1]

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}/v1"

    # -- scripting -----------------------------------------------------------

    def push(self, *replies: Reply) -> None:
        with self._lock:
            self.script.extend(replies)

    def requests(self) -> int:
        with self._lock:
            return self._count

    def _next(self, body: dict[str, Any]) -> Reply:
        with self._lock:
            index = self._count
            self._count += 1
            self.bodies.append(body)
            if self.script:
                return self.script.pop(0)
        if self._default is not None:
            return self._default(index, body)
        if self._tool_every and (index % self._tool_every) == 0 and not _ends_with_tool_result(body):
            return Reply(kind="tool", tool="Calc", arguments={"expression": f"{index}+1"})
        return Reply(kind="text", text=f"answer {index} to: {last_user_text(body)[:80]}")

    # -- serving -------------------------------------------------------------

    async def _handle(self, request: web.Request) -> web.StreamResponse:
        try:
            response = await self._answer(request)
        except _Dropped:
            raise
        except (ConnectionResetError, ConnectionError):
            with self._lock:
                self.aborted += 1
            raise
        with self._lock:
            self.finished += 1
        return response

    async def _answer(self, request: web.Request) -> web.StreamResponse:
        raw = await request.read()
        try:
            body = json.loads(raw or b"{}")
        except ValueError:
            body = {}
        reply = self._next(body)
        with self._lock:
            self.statuses.append(reply.kind)
        stream = bool(body.get("stream"))
        prompt = sum(len(json.dumps(m)) for m in body.get("messages", [])) // 4
        if reply.kind == "status":
            return web.Response(
                status=reply.status,
                text=reply.body or json.dumps({"error": {"message": f"fake {reply.status}"}}),
                headers={"content-type": "application/json", **reply.headers},
            )
        if reply.kind == "drop_before":
            assert request.transport is not None
            request.transport.abort()
            raise _Dropped("dropped on purpose")
        if reply.kind == "silence":
            await asyncio.sleep(reply.seconds)
        if reply.kind == "empty":
            return web.Response(status=200, body=b"", headers={"content-type": "application/json"})
        if not stream:
            return web.json_response(_whole(reply, prompt))
        response = web.StreamResponse(status=200, headers={"content-type": "text/event-stream", **reply.headers})
        await response.prepare(request)
        if reply.kind == "empty_stream":
            await response.write(DONE)
            return response
        if reply.kind == "broken_sse":
            await response.write(_chunk({"role": "assistant", "content": "par"}))
            await response.write(b"data: {this is not json\n\n")
            await response.write(_chunk({"content": "tial"}, finish="stop"))
            await response.write(DONE)
            return response
        if reply.kind == "tool":
            call_id = f"call_{self.requests()}"
            await response.write(_chunk({"role": "assistant", "tool_calls": [
                {"index": 0, "id": call_id, "type": "function", "function": {"name": reply.tool, "arguments": ""}}]}))
            await response.write(_chunk({"tool_calls": [
                {"index": 0, "function": {"arguments": json.dumps(reply.arguments)}}]}))
            await response.write(_chunk({}, finish="tool_calls"))
            await response.write(_usage(prompt, 12))
            await response.write(DONE)
            return response
        # text, slow_text, drop_mid, silence
        await response.write(_chunk({"role": "assistant", "content": ""}))
        pieces = max(1, reply.deltas)
        for index in range(pieces):
            if reply.kind == "slow_text" and reply.seconds:
                await asyncio.sleep(reply.seconds)
            await response.write(_chunk({"content": reply.text if pieces == 1 else f"{reply.text}{index} "}))
            if reply.kind == "drop_mid" and index == pieces // 2:
                assert request.transport is not None
                request.transport.abort()
                raise _Dropped("dropped mid-stream on purpose")
        await response.write(_chunk({}, finish="stop"))
        await response.write(_usage(prompt, 4 * pieces))
        await response.write(DONE)
        return response

    def _serve(self) -> None:
        loop = asyncio.new_event_loop()
        self._loop = loop
        asyncio.set_event_loop(loop)
        app = web.Application(client_max_size=64 * 1024 * 1024)
        app.router.add_post("/v1/chat/completions", self._handle)
        runner = web.AppRunner(app, handle_signals=False, access_log=None)
        self._runner = runner
        loop.run_until_complete(runner.setup())
        site = web.SockSite(runner, self._sock)
        loop.run_until_complete(site.start())
        self._ready.set()
        loop.run_forever()
        loop.run_until_complete(runner.cleanup())
        loop.close()

    def __enter__(self) -> FakeOpenAIServer:
        self._thread = threading.Thread(target=self._serve, name="fake-openai", daemon=True)
        self._thread.start()
        if not self._ready.wait(10):
            raise RuntimeError("the fake server did not start")
        return self

    def __exit__(self, *exc: object) -> None:
        loop = self._loop
        if loop is not None:
            loop.call_soon_threadsafe(loop.stop)
        if self._thread is not None:
            self._thread.join(10)

    def client_connections(self) -> int:
        """TCP connections this process holds open to the server."""
        import psutil

        return sum(
            1
            for conn in psutil.Process().net_connections(kind="tcp")
            if conn.raddr and conn.raddr.port == self.port and conn.status == psutil.CONN_ESTABLISHED
        )


def last_user_text(body: dict[str, Any]) -> str:
    """The text of the last user message of a request body."""
    for message in reversed(body.get("messages") or []):
        if message.get("role") != "user":
            continue
        content = message.get("content")
        if isinstance(content, str):
            return content
        if isinstance(content, list):
            return " ".join(str(part.get("text", "")) for part in content if isinstance(part, dict))
    return ""


def _ends_with_tool_result(body: dict[str, Any]) -> bool:
    messages = body.get("messages") or []
    return bool(messages) and messages[-1].get("role") == "tool"


def _whole(reply: Reply, prompt: int) -> dict[str, Any]:
    if reply.kind == "tool":
        message: dict[str, Any] = {"role": "assistant", "content": None, "tool_calls": [
            {"id": "call_w", "type": "function", "function": {"name": reply.tool, "arguments": json.dumps(reply.arguments)}}]}
        finish = "tool_calls"
    else:
        message = {"role": "assistant", "content": reply.text}
        finish = "stop"
    return {
        "id": "chatcmpl-fake",
        "object": "chat.completion",
        "model": "fake",
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": prompt, "completion_tokens": 4, "total_tokens": prompt + 4},
    }
