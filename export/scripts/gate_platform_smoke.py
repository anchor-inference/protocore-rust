#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a host needs of an installed wheel on its platform, checked where the wheel was installed.

    python -P gate_platform_smoke.py     # exit 0: every check passed; 1: the failures are listed

Run in a fresh environment that holds the wheel with its ``openai``, ``mcp``
and ``testing`` extras and nothing of this repository (the CI of Windows and
macOS, ``.github/workflows/platforms.yml``, after
``export/scripts/gate_wheel_smoke.py``). It checks that

* every module of ``protocore`` imports;
* ``protocore._rs.unbuilt_names()`` is empty: no stand-in of a native item
  was made on this platform;
* a turn on a Python provider (``InMemoryLLMProvider``) that calls a Python
  tool ends with the tool's result read back by the model, driven natively;
* a turn on the native OpenAI-compatible provider, against a server on
  loopback, calls the tool and ends with the server's text: the native
  HTTP client, its pool and its runtime threads work here;
* the monotonic clock the turn reads is ``time.monotonic()``'s: the
  ``_run_started_monotonic`` the native turn stamps lies between two
  readings of Python's clock taken around the turn. A clock of another base
  would put every deadline a host computes from ``time.monotonic()`` hours
  away.

One line per check, then ``platform smoke PASS`` or ``platform smoke FAIL``.
Standard library and the wheel only.
"""
from __future__ import annotations

import asyncio
import importlib
import json
import pkgutil
import platform
import sys
import threading
import time
import traceback
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

#: Modules that need a package no extra of the wheel brings: none today; a module named here is reported, not
#: failed.
OPTIONAL_IMPORTS: frozenset[str] = frozenset()


def _modules() -> list[str]:
    import protocore

    names = ["protocore"]
    failures: list[str] = []
    for info in pkgutil.walk_packages(protocore.__path__, "protocore.", onerror=failures.append):
        names.append(info.name)
    if failures:
        raise RuntimeError(f"walking the package failed at {failures}")
    return names


def check_imports() -> str:
    failed = []
    names = _modules()
    for name in names:
        try:
            importlib.import_module(name)
        except Exception as error:  # noqa: BLE001 - every failure is reported
            if name not in OPTIONAL_IMPORTS:
                failed.append(f"{name}: {type(error).__name__}: {error}")
    if failed:
        raise AssertionError("; ".join(failed))
    return f"{len(names)} modules"


def check_unbuilt() -> str:
    from protocore import _rs

    names = list(_rs.unbuilt_names())
    if names:
        raise AssertionError(f"stand-ins were made: {names}")
    return "none"


def _engine(provider: Any, registry: Any, run_id: str) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
                                                  InMemorySkillStore)

    return QueryEngine(
        config=QueryEngineConfig(run_id=run_id, tenant_id="t", account_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=65_536)),
        llm_provider=provider, tool_registry=registry, event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())


def _calc() -> Any:
    from protocore.contracts.tools import Tool, ToolContext
    from protocore.contracts.types import ToolDefinition, ToolParameterSchema, ToolResult

    class Calc(Tool):
        calls = 0

        @property
        def name(self) -> str:
            return "Calc"

        @property
        def definition(self) -> ToolDefinition:
            return ToolDefinition(name="Calc", description="add numbers", parameters=ToolParameterSchema(
                properties={"expression": {"type": "string"}}, required=["expression"]))

        async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
            type(self).calls += 1
            return ToolResult(tool_call_id="", content="2")

    return Calc()


def _run(engine: Any, text: str) -> tuple[list[Any], float, float]:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    async def drain() -> list[Any]:
        return [event async for event in engine.run(Message(role=MessageRole.user,
                                                            content_blocks=[TextBlock(text=text)]))]

    before = time.monotonic()
    events = asyncio.run(drain())
    return events, before, time.monotonic()


def _tool_turn_result(engine: Any, events: list[Any]) -> tuple[list[Any], list[str], str]:
    from protocore.contracts.types import ToolResultBlock
    from protocore.runtime.events import EventType
    from protocore.runtime.loop_state import LoopState

    if engine.state is not LoopState.COMPLETED:
        raise AssertionError(f"the turn ended in {engine.state}")
    stops = [event.payload.get("stop_reason") for event in events if event.type is EventType.MESSAGE_STOP]
    results = [block.content for message in engine.history_snapshot() for block in message.content_blocks
               if isinstance(block, ToolResultBlock)]
    last = engine.history_snapshot()[-1]
    text = "".join(getattr(block, "text", "") for block in last.content_blocks)
    return stops, results, text


def check_python_provider() -> str:
    from protocore import _rs
    from protocore.tests_support.adapters import InMemoryLLMProvider, InMemoryToolRegistry

    llm = InMemoryLLMProvider()
    llm.queue_tool_call_response(tool_call_id="call_1", tool_name="Calc", tool_input={"expression": "1+1"})
    llm.queue_response(text="the sum is 2")
    registry = InMemoryToolRegistry()
    calc = _calc()
    registry.register(calc)
    engine = _engine(llm, registry, "smoke-python-provider")
    drives = _rs.runtime_info()["drives_native"]
    events, before, after = _run(engine, "add 1 and 1")
    stops, results, text = _tool_turn_result(engine, events)
    moved = _rs.runtime_info()["drives_native"] - drives
    if calc.calls != 1 or results != ["2"] or "2" not in text or moved < 1:
        raise AssertionError(f"tool calls {calc.calls}, results {results}, last text {text!r}, stops {stops}, "
                             f"native drives {moved}")
    _clock(engine, before, after)
    return f"stops {stops}, tool result {results}, native drives {moved}"


def _clock(engine: Any, before: float, after: float) -> None:
    started = getattr(engine, "_run_started_monotonic", None)
    if not isinstance(started, float) or not before - 1.0 <= started <= after + 1.0:
        raise AssertionError(f"_run_started_monotonic {started!r} is not between the readings of time.monotonic() "
                             f"{before:.3f} and {after:.3f} around the turn: the native clock has another base")


def _sse(*chunks: dict[str, Any]) -> bytes:
    return ("".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n").encode()


def _delta(delta: dict[str, Any], finish: str | None = None) -> dict[str, Any]:
    return {"id": "c", "object": "chat.completion.chunk",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args: object) -> None:
        pass

    def do_POST(self) -> None:  # noqa: N802 - the http.server hook
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        self.server.bodies.append(body)  # type: ignore[attr-defined]
        usage = {"id": "c", "object": "chat.completion.chunk", "choices": [],
                 "usage": {"prompt_tokens": 40, "completion_tokens": 5}}
        if body["messages"][-1]["role"] == "tool":
            payload = _sse(_delta({"role": "assistant", "content": "the sum is 2"}), _delta({}, "stop"), usage)
        else:
            call = {"index": 0, "id": "call_1", "type": "function",
                    "function": {"name": "Calc", "arguments": json.dumps({"expression": "1+1"})}}
            payload = _sse(_delta({"role": "assistant", "tool_calls": [call]}), _delta({}, "tool_calls"), usage)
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


def check_native_provider() -> str:
    from protocore.native.openai import NativeOpenAICompatibleProvider
    from protocore.providers.openai_compat import EndpointSpec
    from protocore.tests_support.adapters import InMemoryToolRegistry

    httpd = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    httpd.daemon_threads = True
    httpd.bodies = []  # type: ignore[attr-defined]
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    try:
        provider = NativeOpenAICompatibleProvider(
            EndpointSpec(name="local", base_url=f"http://127.0.0.1:{httpd.server_address[1]}/v1"))
        registry = InMemoryToolRegistry()
        calc = _calc()
        type(calc).calls = 0
        registry.register(calc)
        engine = _engine(provider, registry, "smoke-native-provider")
        events, before, after = _run(engine, "add 1 and 1")
        stops, results, text = _tool_turn_result(engine, events)
    finally:
        httpd.shutdown()
        httpd.server_close()
    requests = len(httpd.bodies)  # type: ignore[attr-defined]
    if stops != ["tool_use", "end_turn"] or results != ["2"] or text != "the sum is 2" or requests != 2:
        raise AssertionError(f"stops {stops}, results {results}, last text {text!r}, requests {requests}")
    _clock(engine, before, after)
    return f"stops {stops}, {requests} requests over loopback"


CHECKS = (("imports", check_imports), ("unbuilt", check_unbuilt), ("python provider", check_python_provider),
          ("native provider", check_native_provider))


def main() -> int:
    print(f"python      {platform.python_version()} {platform.system()} {platform.machine()}")
    failed = 0
    for name, check in CHECKS:
        try:
            print(f"ok          {name}: {check()}")
        except Exception as error:  # noqa: BLE001 - every check is reported
            failed += 1
            print(f"FAIL        {name}: {type(error).__name__}: {error}")
            traceback.print_exc(file=sys.stdout)
    print(f"platform smoke {'FAIL' if failed else 'PASS'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
