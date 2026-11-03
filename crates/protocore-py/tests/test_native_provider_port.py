# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native provider as a port of the engine.

An instance of ``NativeOpenAICompatibleProvider`` given to the engine as its
``ILLMProvider`` is the crate's provider, called on a worker without the GIL
(lane ``native``); a subclass that overrides a port method has that method
called on the host and the rest stay native (lane ``partial``); any other
object is a host object (lane ``compat``). The text turn of the native engine
(``_ProviderTurn``: ``QueryEngine.admit`` and ``drive`` on the in-memory
adapters) takes its answer from the server through whichever lane the object
took.
"""
from __future__ import annotations

import asyncio
import json
import threading
from typing import Any

import pytest

pytest.importorskip("httpx")
from protocore._rs import native as _native  # noqa: E402
from protocore._rs import runtime_info  # noqa: E402
from protocore.contracts.llm import LLMRequest, LLMResponse, ProviderDelta, ProviderDeltaKind  # noqa: E402
from protocore.native import run_generator  # noqa: E402
from protocore.native.openai import NativeOpenAICompatibleProvider  # noqa: E402
from protocore.providers.spend import SpendEnd  # noqa: E402

from test_native_provider_server import make  # noqa: E402

if not hasattr(_native, "_ProviderTurn"):
    pytest.skip("the wheel is built without the feature rt-testing", allow_module_level=True)

STREAM = ("sse", [
    json.dumps({"choices": [{"delta": {"content": "hi "}, "finish_reason": None}]}),
    json.dumps({"choices": [{"delta": {"content": "there"}, "finish_reason": "stop"}]}),
    json.dumps({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 3}}),
])


async def text_turn(provider: Any, prompt: str = "hello") -> list[dict[str, Any]]:
    turn = _native._ProviderTurn(provider, prompt)
    return [event async for event in run_generator(None, turn)]


def kinds(events: list[dict[str, Any]]) -> list[str]:
    return [event["type"] for event in events]


async def test_a_text_turn_of_the_engine_runs_through_the_native_provider() -> None:
    server = await make([STREAM])
    provider = NativeOpenAICompatibleProvider(server.spec())
    assert _native._ProviderTurn(provider, "x").lane == "native"
    before = runtime_info()
    events = await text_turn(provider)
    after = runtime_info()
    assert kinds(events)[-1] == "message_stop" and "content_block_delta" in kinds(events)
    texts = [e["payload"]["delta"]["text"] for e in events if e["type"] == "content_block_delta"]
    assert "".join(texts) == "hi there"
    stop = events[-1]["payload"]
    assert stop["tokens_used"]["input"] == 7 and stop["tokens_used"]["output"] == 3
    # The server saw the engine's request, built by the native provider.
    assert server.seen[0]["stream"] is True and server.seen[0]["messages"][-1] == {"role": "user", "content": "hello"}
    assert after["drives_native"] == before["drives_native"] + 1
    assert after["drives_total"] == before["drives_total"] + 1
    # The model was called from a worker: the GIL was not taken there (counted
    # only in a build with `count-gil`; the key is absent otherwise).
    assert after.get("py_enter_on_workers") == before.get("py_enter_on_workers")


async def test_the_callbacks_of_the_provider_run_in_the_engines_consumer_task() -> None:
    server = await make([STREAM])
    seen: list[tuple[str, int, asyncio.Task[Any] | None]] = []

    class Ledger:
        async def reserve(self, estimate: Any) -> str:
            seen.append(("reserve", threading.get_ident(), asyncio.current_task()))
            return "r"

        async def settle(self, reservation: str, settlement: Any) -> None:
            seen.append(("settle", threading.get_ident(), asyncio.current_task()))

        async def release(self, reservation: str, *, outcome: SpendEnd, detail: str) -> None:
            seen.append(("release", threading.get_ident(), asyncio.current_task()))

    provider = NativeOpenAICompatibleProvider(server.spec(), admission=Ledger())
    task = asyncio.current_task()
    before = runtime_info().get("py_enter_on_workers")
    events = await text_turn(provider)
    assert kinds(events)[-1] == "message_stop"
    assert [name for name, *_ in seen] == ["reserve", "settle"]
    assert all(thread == threading.get_ident() and at is task for _, thread, at in seen)
    assert runtime_info().get("py_enter_on_workers") == before


async def test_a_subclass_that_overrides_a_port_method_is_a_partial_port() -> None:
    server = await make([STREAM])
    calls: list[str] = []

    class Mine(NativeOpenAICompatibleProvider):
        async def complete_text(self, request: LLMRequest) -> LLMResponse:
            calls.append("complete_text")
            return await super().complete_text(request)

    provider = Mine(server.spec())
    assert _native._ProviderTurn(provider, "x").lane == "partial"
    # The turn streams: the method that was not overridden stays native.
    events = await text_turn(provider)
    assert kinds(events)[-1] == "message_stop" and calls == []


async def test_a_subclass_that_overrides_the_stream_is_called_on_the_host() -> None:
    server = await make([STREAM])
    calls: list[str] = []

    class Mine(NativeOpenAICompatibleProvider):
        def stream_with_tools(self, request: LLMRequest) -> Any:
            calls.append("stream_with_tools")
            return super().stream_with_tools(request)

    provider = Mine(server.spec())
    assert _native._ProviderTurn(provider, "x").lane == "partial"
    before = runtime_info()["inline_host_calls"]
    events = await text_turn(provider)
    assert kinds(events)[-1] == "message_stop" and calls == ["stream_with_tools"]
    assert runtime_info()["inline_host_calls"] > before


async def test_a_python_provider_is_a_host_object_and_gives_the_same_turn() -> None:
    server = await make([STREAM])

    class Mine:
        def __init__(self) -> None:
            self.native = NativeOpenAICompatibleProvider(server.spec())

        def stream_with_tools(self, request: LLMRequest) -> Any:
            return self.native.stream_with_tools(request)

        async def complete_text(self, request: LLMRequest) -> LLMResponse:
            return await self.native.complete_text(request)

        async def complete_structured(self, request: LLMRequest, schema: dict[str, Any]) -> LLMResponse:
            return await self.native.complete_structured(request, schema)

        def count_tokens(self, text: str, model: str | None = None) -> int:
            return self.native.count_tokens(text, model)

    assert _native._ProviderTurn(Mine(), "x").lane == "compat"
    events = await text_turn(Mine())
    assert kinds(events)[-1] == "message_stop"
    assert "".join(e["payload"]["delta"]["text"] for e in events if e["type"] == "content_block_delta") == "hi there"


def test_the_provider_answers_the_methods_of_the_protocol() -> None:
    provider = NativeOpenAICompatibleProvider(__import__("protocore.providers.openai_compat", fromlist=["EndpointSpec"]).EndpointSpec(name="e", base_url="http://127.0.0.1:1/v1"))
    assert provider.count_tokens("") == 0 and provider.count_tokens("abc") >= 1
    assert provider.vision_support().images is False
    assert provider.request_headers()["content-type"] == "application/json"
    assert isinstance(provider.endpoint, object) and provider.endpoint.name == "e"
    assert ProviderDelta and ProviderDeltaKind


def _engine(llm: Any) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
            tool_rules_mark_key="k", rc=LoopConstants(),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def test_the_python_engines_text_turn_takes_the_native_provider_as_its_model_port() -> None:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    server = await make([STREAM])
    seen: list[str] = []

    class Ledger:
        async def reserve(self, estimate: Any) -> str:
            seen.append("reserve")
            return "r"

        async def settle(self, reservation: str, settlement: Any) -> None:
            seen.append("settle")

        async def release(self, reservation: str, *, outcome: SpendEnd, detail: str) -> None:
            seen.append("release")

    provider = NativeOpenAICompatibleProvider(server.spec(), admission=Ledger())
    engine = _engine(provider)
    before = runtime_info()
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])
    events = [event async for event in engine.run(message)]
    after = runtime_info()
    assert after["drives_native"] == before["drives_native"] + 1
    assert events[-1].type.value == "message_stop" and events[-1].payload["outcome"] == "completed"
    assert engine.history[-1].content_blocks[0].text == "hi there"
    assert server.seen and server.seen[0]["messages"][-1] == {"role": "user", "content": "hello"}
    assert seen == ["reserve", "settle"]
    assert after.get("py_enter_on_workers") == before.get("py_enter_on_workers")
