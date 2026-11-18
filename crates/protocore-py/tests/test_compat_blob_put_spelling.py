# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The host's ``IBlobStore.put`` is called with the arguments spelled as the reference spells them.

Compaction, the entry cap and the summariser's originals call
``put(tenant_id=..., content=..., content_type=..., metadata=...)``, every
argument by keyword; the dispatcher stores a tool's inline image as
``put(tenant_id, data, content_type=..., metadata=...)``. A host's store
with keyword-only parameters, or a wrapper taking ``**kwargs``, sees the
call it would see on the reference.
"""
from __future__ import annotations

import asyncio
import hashlib
from typing import Any

from protocore import LoopConstants, Message, MessageRole, TextBlock, ToolResult
from protocore.contracts.blob import IBlobStore
from protocore.contracts.llm import ILLMProvider, LLMResponse, LLMStreamEvent
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import BlobMetadata, StopReason, ToolDefinition, ToolParameterSchema, ToolResultImage
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Recording(IBlobStore):
    def __init__(self) -> None:
        self.calls: list[tuple[int, tuple[str, ...], str]] = []
        self.data: dict[str, bytes] = {}

    async def put(self, *args: Any, **kwargs: Any) -> BlobMetadata:
        label = (kwargs.get("metadata") or {}).get("label", "")
        self.calls.append((len(args), tuple(sorted(kwargs)), label))
        tenant = kwargs.get("tenant_id", args[0] if args else None)
        content = kwargs.get("content", args[1] if len(args) > 1 else None)
        digest = hashlib.sha256(content).hexdigest()
        ref = "b" + digest[:12]
        self.data[ref] = content
        return BlobMetadata(
            ref=ref,
            tenant_id=tenant,
            content_type=kwargs.get("content_type", "application/octet-stream"),
            size_bytes=len(content),
            sha256=digest,
            metadata=kwargs.get("metadata") or {},
        )

    async def get(self, tenant_id: str, ref: str) -> bytes:
        return self.data[ref]

    async def get_stream(self, tenant_id: str, ref: str):
        yield self.data[ref]

    async def head(self, tenant_id: str, ref: str) -> BlobMetadata:
        raise KeyError(ref)

    async def exists(self, tenant_id: str, ref: str) -> bool:
        return ref in self.data

    async def delete(self, tenant_id: str, ref: str) -> None:
        self.data.pop(ref, None)

    async def list_prefix(self, tenant_id: str, prefix: str, *, limit: int = 1000) -> list[BlobMetadata]:
        return []


class _Provider(ILLMProvider):
    def __init__(self, tool: str) -> None:
        self.tool = tool
        self.calls = 0

    async def stream_with_tools(self, request: Any):
        self.calls += 1
        yield LLMStreamEvent(name="message_start", payload={})
        if self.calls == 1:
            cid = "c1"
            yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": cid, "tool_name": self.tool})
            yield LLMStreamEvent(name="tool_use_input_delta", payload={"tool_call_id": cid, "partial_input_json": "{}"})
            yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": cid, "final_input": {}})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
            return
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    async def complete_structured(self, request: Any, schema: Any) -> Any:
        raise NotImplementedError

    async def complete_text(self, request: Any) -> LLMResponse:
        return LLMResponse(
            message=Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="S")]),
            stop_reason=StopReason.end_turn,
        )


class _Shot(Tool):
    name = "Shot"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(name="Shot", description="an image", parameters=ToolParameterSchema(properties={}))

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        return ToolResult(tool_call_id="", content="ok", images=(ToolResultImage(data=b"\x89PNG-bytes"),))


class _Dump(Tool):
    name = "Dump"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(name="Dump", description="a lot of text", parameters=ToolParameterSchema(properties={}))

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        return ToolResult(tool_call_id="", content="row " * 4000)


def _run(tool: Tool, rc: LoopConstants) -> list[tuple[int, tuple[str, ...], str]]:
    registry = InMemoryToolRegistry()
    registry.register(tool)
    blobs = _Recording()
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m", rc=rc),
        llm_provider=_Provider(tool.name),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=blobs,
    )

    async def drive() -> None:
        async for _ in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
            pass

    asyncio.run(drive())
    return blobs.calls


def test_a_large_result_is_stored_by_keyword() -> None:
    rc = LoopConstants(
        model_context_window=2048,
        request_context_safety_tokens=0,
        compaction_trigger_ratio=0.5,
        compaction_keep_recent_turns=1,
    )
    calls = _run(_Dump(), rc)
    assert calls, "nothing was stored"
    for positional, keywords, _ in calls:
        assert positional == 0
        assert keywords == ("content", "content_type", "metadata", "tenant_id")


def test_a_tool_image_is_stored_with_tenant_and_bytes_positional() -> None:
    calls = _run(_Shot(), LoopConstants(model_context_window=32_000))
    assert [c for c in calls if c[2] == "tool_result_image"] == [
        (2, ("content_type", "metadata"), "tool_result_image")
    ]
