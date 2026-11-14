# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Whole turns of an engine on the native provider, over a real socket.

The provider's own tests answer it through a fake transport or one request at
a time; here an engine drives it the way a host does - a turn that calls a
tool, so two requests go out over one pooled keep-alive connection, the
second while the first connection is being put back - fifty times in a row.
That is where the loop's thread, polling the turn inline with the GIL held,
meets the runtime's threads inside ``hyper``'s pool. A turn that never ends
is a deadlock: the watchdog dumps every thread's stack and ends the process
rather than leaving CI to wait for its own timeout.
"""
from __future__ import annotations

import faulthandler
import json
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import (
    Message,
    MessageRole,
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResult,
    ToolResultBlock,
)
from protocore.native.openai import NativeOpenAICompatibleProvider
from protocore.providers.openai_compat import EndpointSpec
from protocore.runtime.events import EventType
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

TURNS = 50
#: Far above what fifty local turns take (well under a second each).
WATCHDOG_SECONDS = 120


def _sse(*chunks: dict[str, Any]) -> bytes:
    body = "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n"
    return body.encode()


def _delta(delta: dict[str, Any], finish: str | None = None) -> dict[str, Any]:
    return {"id": "c", "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}


def _usage() -> dict[str, Any]:
    return {"id": "c", "object": "chat.completion.chunk", "choices": [], "usage": {"prompt_tokens": 40, "completion_tokens": 5}}


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"  # keep-alive: the provider's pool reuses the connection

    def log_message(self, *args: object) -> None:
        pass

    def do_POST(self) -> None:  # noqa: N802 - the http.server hook
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        self.server.bodies.append(body)  # type: ignore[attr-defined]
        if body["messages"][-1]["role"] == "tool":
            payload = _sse(_delta({"role": "assistant", "content": "the sum is 2"}), _delta({}, "stop"), _usage())
        else:
            call = {"index": 0, "id": f"call_{len(self.server.bodies)}", "type": "function",  # type: ignore[attr-defined]
                    "function": {"name": "Calc", "arguments": json.dumps({"expression": "1+1"})}}
            payload = _sse(_delta({"role": "assistant", "tool_calls": [call]}), _delta({}, "tool_calls"), _usage())
        # Chunked, one event per chunk, as a model server streams: the end of
        # the body is read by the connection's task on a runtime thread, which
        # then puts the connection back into the pool.
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("transfer-encoding", "chunked")
        self.end_headers()
        for event in payload.split(b"\n\n"):
            if event:
                piece = event + b"\n\n"
                self.wfile.write(f"{len(piece):x}\r\n".encode() + piece + b"\r\n")
                self.wfile.flush()
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()


class _Calc(Tool):
    def __init__(self) -> None:
        self.calls = 0

    @property
    def name(self) -> str:
        return "Calc"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Calc",
            description="add numbers",
            parameters=ToolParameterSchema(properties={"expression": {"type": "string"}}, required=["expression"]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self.calls += 1
        return ToolResult(tool_call_id="", content="2")


@pytest.fixture
def server():
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    httpd.daemon_threads = True
    httpd.bodies = []  # type: ignore[attr-defined]
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    yield httpd
    httpd.shutdown()
    httpd.server_close()


@pytest.fixture
def watchdog(capsys):
    # The dump goes to the real stderr, not to the capture the process ends
    # with: a descriptor of it is taken while capturing is off.
    with capsys.disabled():
        stderr = os.dup(2)
    faulthandler.dump_traceback_later(WATCHDOG_SECONDS, exit=True, file=stderr)
    yield
    faulthandler.cancel_dump_traceback_later()
    os.close(stderr)


async def test_fifty_tool_turns_on_the_native_provider_end(server, watchdog) -> None:
    provider = NativeOpenAICompatibleProvider(
        EndpointSpec(name="local", base_url=f"http://127.0.0.1:{server.server_address[1]}/v1")
    )
    calc = _Calc()
    registry = InMemoryToolRegistry()
    registry.register(calc)
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-native-turns",
            tenant_id="t",
            account_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=65_536),
        ),
        llm_provider=provider,
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )

    for index in range(TURNS):
        if engine.is_terminal:
            engine.rearm()
        events = [
            evt
            async for evt in engine.run(
                Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"add 1 and 1 ({index})")])
            )
        ]
        assert engine.state is LoopState.COMPLETED, index
        stops = [evt.payload.get("stop_reason") for evt in events if evt.type is EventType.MESSAGE_STOP]
        assert stops == ["tool_use", "end_turn"], (index, stops)

    assert calc.calls == TURNS
    assert len(server.bodies) == 2 * TURNS
    results = [
        block
        for message in engine.history_snapshot()
        for block in message.content_blocks
        if isinstance(block, ToolResultBlock)
    ]
    assert len(results) == TURNS
    assert all(block.content == "2" for block in results)
