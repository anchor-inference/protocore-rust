# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Probe: the text an integer past 64 bits is written into, outside a model's own dump.

Run on the pinned checkout (its path the first argument) and on the wheel; prints one JSON
object, case -> answer. Every answer carries the text (or what it parses to, with integers
kept) and whether it names the key of the wheel's stand-in for such an integer.
"""
from __future__ import annotations

import asyncio
import hashlib
import json
import sys
from typing import Any

if len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

import httpx  # noqa: E402

from protocore.contracts.config import ConstantGroup  # noqa: E402
from protocore.contracts.llm import LLMRequest  # noqa: E402
from protocore.contracts.runtime_constants import LoopConstants  # noqa: E402
from protocore.contracts.tools import Tool  # noqa: E402
from protocore.contracts.types import BlobMetadata, Message, MessageRole, TextBlock, ToolDefinition, ToolResult  # noqa: E402
from protocore.providers.openai_compat import EndpointSpec  # noqa: E402
from protocore.providers.openai_compat.spec import TokenizeDialect  # noqa: E402
from protocore.runtime.context.compaction import _store_originals  # noqa: E402
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig  # noqa: E402
from protocore.runtime.tool_surface import read_tool_surface  # noqa: E402
from protocore.tests_support.adapters import (  # noqa: E402
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

try:  # the wheel's native provider; the pin has the Python one only
    from protocore.native.openai import NativeOpenAICompatibleProvider as Provider
except ImportError:
    from protocore.providers.openai_compat import OpenAICompatibleProvider as Provider

BIG = 2**70
NEGATIVE = -(2**90) + 7
MARKER = "$protocore.int"
ANSWER = {"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 3, "completion_tokens": 1}}
STREAM = "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in (
    {"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]},
    {"choices": [], "usage": {"prompt_tokens": 2, "completion_tokens": 1}},
)) + "data: [DONE]\n\n"

answers: dict[str, Any] = {}


def text_answer(text: str) -> dict[str, Any]:
    return {"marker": MARKER in text, "text": text}


def body_answer(raw: bytes) -> dict[str, Any]:
    text = raw.decode()
    return {"marker": MARKER in text, "body": json.loads(text)}


def tool(maximum: int) -> ToolDefinition:
    return ToolDefinition.model_validate({
        "name": "pick",
        "description": "Pick a number.",
        "parameters": {
            "properties": {"n": {"type": "integer", "maximum": maximum, "enum": [1, maximum, NEGATIVE]}},
            "required": ["n"],
        },
    })


def request() -> LLMRequest:
    return LLMRequest.model_validate({
        "model": "m",
        "tools": [tool(BIG).model_dump()],
        "messages": [
            {"role": "user", "content_blocks": [{"kind": "text", "text": "pick"}], "metadata": {"n": BIG}},
            {"role": "assistant", "content_blocks": [
                {"kind": "tool_use", "tool_call_id": "c1", "name": "pick", "arguments_json": json.dumps({"n": BIG})},
            ]},
            {"role": "tool", "content_blocks": [
                {"kind": "tool_result", "tool_call_id": "c1", "content": "done", "metadata": {"n": NEGATIVE}},
            ]},
        ],
    })


def spec(**extra: Any) -> EndpointSpec:
    return EndpointSpec(name="e", base_url="http://llm.invalid/v1", extra_body={"seed": BIG, "nested": [{"n": NEGATIVE}]}, **extra)


async def provider_bodies() -> None:
    seen: list[httpx.Request] = []

    async def handler(sent: httpx.Request) -> httpx.Response:
        seen.append(sent)
        if sent.url.path.endswith("/tokenize"):
            return httpx.Response(200, json={"count": 11})
        if json.loads(sent.content).get("stream"):
            return httpx.Response(200, content=STREAM.encode(), headers={"content-type": "text/event-stream"})
        return httpx.Response(200, json=ANSWER)

    client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    provider = Provider(spec(tokenize=TokenizeDialect.vllm), client=client)
    await provider.complete_text(request())
    answers["provider: complete"] = body_answer(seen[-1].content)
    [delta async for delta in provider.stream_with_tools(request())]
    answers["provider: stream"] = body_answer(seen[-1].content)
    answers["provider: tokenize count"] = await provider.count_request_tokens(request())
    answers["provider: tokenize body"] = body_answer(seen[-1].content)
    await client.aclose()


class Blobs:
    def __init__(self) -> None:
        self.kept: list[bytes] = []

    async def put(self, *, tenant_id: str, content: bytes, content_type: str, metadata: dict[str, Any]) -> Any:
        self.kept.append(content)
        return BlobMetadata(ref=f"r{len(self.kept)}", tenant_id=tenant_id, content_type=content_type,
                            size_bytes=len(content), sha256=hashlib.sha256(content).hexdigest(),
                            metadata=metadata)


async def originals() -> None:
    blobs = Blobs()
    messages = list(request().messages)
    pointer = await _store_originals(messages, blobs, "t", label="span")
    answers["originals: pointer"] = pointer
    answers["originals: payload"] = text_answer(blobs.kept[0].decode())


def surface() -> None:
    read = read_tool_surface([tool(BIG), tool(NEGATIVE)])
    answers["surface: digest"] = read.digest
    answers["surface: definitions"] = [text_answer(d) for d in read.definitions]


class Pick(Tool):
    @property
    def name(self) -> str:
        return "pick"

    @property
    def definition(self) -> ToolDefinition:
        return tool(BIG)

    async def invoke(self, context: Any, arguments: dict[str, Any]) -> ToolResult:
        return ToolResult(tool_call_id="", content="picked")


async def turn() -> None:
    """The digest of the surface a turn advertises: the turn writes the definitions itself."""
    registry = InMemoryToolRegistry()
    registry.register(Pick())
    llm = InMemoryLLMProvider()
    llm.queue_response(text="done")
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 tool_rules_mark_key="k", rc=LoopConstants()),
        llm_provider=llm, tool_registry=registry, event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore(),
    )
    events = [event async for event in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")]))]
    adverts = [event.payload for event in events if event.type.value == "tool_surface_advertised"]
    answers["turn: advertised digest"] = [advert["tool_surface_digest"] for advert in adverts]
    answers["turn: advertised digest is the surface's"] = (
        [advert["tool_surface_digest"] for advert in adverts] == [read_tool_surface([tool(BIG)]).digest])


def constant_group() -> None:
    group = ConstantGroup.model_validate({
        "key": "g",
        "owner": "o",
        "specs": [{"name": "wide", "kind": "int", "default": BIG, "group": "g", "owner": "o", "description": "a wide default"}],
    })
    answers["constant group: dump json"] = text_answer(group.model_dump_json())
    answers["constant group: dump json indent"] = text_answer(group.model_dump_json(indent=2))


surface()
asyncio.run(turn())
asyncio.run(provider_bodies())
asyncio.run(originals())
constant_group()
print(json.dumps(answers, sort_keys=True, default=str))
