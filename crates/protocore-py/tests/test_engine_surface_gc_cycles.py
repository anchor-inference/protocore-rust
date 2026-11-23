# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An engine in a reference cycle through its ports is collected, as the pin's is.

A host that makes an engine per request and gives it a provider, a tool or a
dispatcher that refers back to the engine (a subagent tool, a ``stop`` tool,
a dispatcher with ``self.engine``) leaves a cycle ``engine -> port -> host
object -> engine`` behind. The pin, plain Python, collects it; the wheel's
engine holds its ports natively, so its class tells the collector what they
hold. An engine a turn is running on is never collected under the turn.
"""
from __future__ import annotations

import asyncio
import gc
import weakref
from typing import Any

import pytest

from protocore.contracts.llm import LLMStreamEvent
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import (
    Message,
    MessageRole,
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResult,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.tool_dispatch import ToolDispatcher
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Provider:
    def __init__(self, calls: int = 0) -> None:
        self.calls = calls
        self.seen = 0

    async def stream_with_tools(self, request):  # type: ignore[no-untyped-def]  # noqa: ARG002
        self.seen += 1
        yield LLMStreamEvent(name="message_start", payload={})
        if self.seen <= self.calls:
            yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": f"c{self.seen}", "tool_name": "T"})
            yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": f"c{self.seen}", "final_input": {}})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
            return
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


class _Tool(Tool):
    name = "T"
    definition = ToolDefinition(name="T", description="t", parameters=ToolParameterSchema(properties={}))

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:  # noqa: ARG002
        return ToolResult(tool_call_id="tc", content="ok")


class _Dispatcher(ToolDispatcher):
    def __init__(self) -> None:  # the pin's constructor wants an engine's parts; none are used here
        self.engine = None

    async def dispatch(self, **kwargs):  # type: ignore[no-untyped-def]  # noqa: ARG002
        if False:
            yield None


def _engine(provider: Any = None, registry: Any = None) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=64_000)),
        llm_provider=provider or _Provider(),  # type: ignore[arg-type]
        tool_registry=registry or InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _provider_holds_it() -> QueryEngine:
    provider = _Provider()
    engine = _engine(provider)
    provider.engine = engine
    return engine


def _tool_holds_it() -> QueryEngine:
    registry = InMemoryToolRegistry()
    tool = _Tool()
    registry.register(tool)
    engine = _engine(registry=registry)
    tool.engine = engine
    return engine


def _dispatcher_holds_it() -> QueryEngine:
    engine = _engine()
    dispatcher = _Dispatcher()
    dispatcher.engine = engine
    engine._tool_dispatcher = dispatcher
    return engine


def _all_of_them() -> QueryEngine:
    engine = _tool_holds_it()
    engine.llm.engine = engine
    dispatcher = _Dispatcher()
    dispatcher.engine = engine
    engine._tool_dispatcher = dispatcher
    return engine


CYCLES = {
    "provider": _provider_holds_it,
    "tool": _tool_holds_it,
    "dispatcher": _dispatcher_holds_it,
    "all": _all_of_them,
}


@pytest.mark.parametrize("cycle", sorted(CYCLES))
def test_an_engine_its_ports_refer_back_to_is_collected(cycle: str) -> None:
    engine = CYCLES[cycle]()
    ref = weakref.ref(engine)
    del engine
    gc.collect()
    assert ref() is None


@pytest.mark.asyncio
@pytest.mark.turn_paths("consumer", "runtime")
@pytest.mark.parametrize("calls", [0, 2])
async def test_an_engine_that_ran_turns_is_collected_too(turn_path, calls: int) -> None:  # noqa: ARG001
    registry = InMemoryToolRegistry()
    tool = _Tool()
    registry.register(tool)
    provider = _Provider(calls)
    engine = _engine(provider, registry)
    provider.engine = engine
    tool.engine = engine
    for text in ("one", "two"):
        if engine.is_terminal:
            engine.rearm()
        async for _ in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])):
            pass
    _ = list(engine.history)
    ref = weakref.ref(engine)
    del engine, provider, tool, registry
    # The provider's streams the turn let go of are closed by tasks of the
    # loop (`aclose()`), which hold them until they run.
    for _ in range(10):
        await asyncio.sleep(0)
    gc.collect()
    assert ref() is None


@pytest.mark.asyncio
async def test_an_engine_is_not_collected_under_its_running_turn() -> None:
    gate = asyncio.Event()

    class _Waiting(_Provider):
        async def stream_with_tools(self, request):  # type: ignore[no-untyped-def]
            await gate.wait()
            async for event in super().stream_with_tools(request):
                yield event

    provider = _Waiting()
    engine = _engine(provider)
    provider.engine = engine
    ref = weakref.ref(engine)

    async def drive(e: QueryEngine) -> list[Any]:
        return [x async for x in e.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")]))]

    task = asyncio.ensure_future(drive(engine))
    del engine, provider
    await asyncio.sleep(0.05)
    gc.collect()
    assert ref() is not None
    gate.set()
    events = await task
    assert events
    assert ref() is not None and ref().state.value == "completed"  # type: ignore[union-attr]


def test_the_in_memory_registry_shows_its_tools_to_the_collector() -> None:
    registry = InMemoryToolRegistry()
    tool = _Tool()
    tool.registry = registry
    registry.register(tool)
    ref = weakref.ref(registry)
    del registry, tool
    gc.collect()
    assert ref() is None


def test_a_native_value_object_shows_what_it_holds_to_the_collector() -> None:
    from protocore.runtime.context.compaction import CompactionState

    class _Sentinel:
        pass

    refs: list[Any] = []
    state = CompactionState(blob_refs_created=refs)
    assert any(r is state.blob_refs_created for r in gc.get_referents(state))
    sentinel = _Sentinel()
    state.blob_refs_created.append({"state": state, "sentinel": sentinel})
    ref = weakref.ref(sentinel)
    del state, refs, sentinel
    gc.collect()
    assert ref() is None
