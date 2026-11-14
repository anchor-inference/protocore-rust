# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A native wait a host awaits on its loop, woken from a worker of the runtime.

A host follows the run's events (``InMemoryEventStream.subscribe``) while a
turn runs on the runtime alone (a long history): every event the turn emits
wakes the subscriber's wait on a worker. The worker never takes the GIL for
it: the wake is a job of the loop's queue, run on the loop's thread.
"""
from __future__ import annotations

import asyncio

import pytest

from protocore.contracts.llm import LLMStreamEvent
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.native import runtime_info
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

pytestmark = pytest.mark.turn_paths("runtime", "consumer")


class _Provider:
    async def stream_with_tools(self, request):  # type: ignore[no-untyped-def]  # noqa: ARG002
        yield LLMStreamEvent(name="message_start", payload={})
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


@pytest.mark.asyncio
async def test_a_subscriber_woken_by_a_turn_on_the_runtime_costs_no_gil_on_a_worker(turn_path) -> None:  # noqa: ARG001
    before = runtime_info().get("worker_gil_entries")
    if before is None:
        pytest.skip("the wheel does not count the GIL entries of the workers (feature count-gil)")
    stream = InMemoryEventStream()
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-follow", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=64_000),
        ),
        llm_provider=_Provider(),  # type: ignore[arg-type]
        tool_registry=InMemoryToolRegistry(),
        event_stream=stream,
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    seen: list[object] = []

    async def follow() -> None:
        async for event in stream.subscribe(run_id="run-follow", tenant_id="t"):
            seen.append(event)

    task = asyncio.create_task(follow())
    await asyncio.sleep(0)
    for i in range(10):
        if engine.is_terminal:
            engine.rearm()
        message = Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"q{i}")])
        async for _ in engine.run(message):
            pass
    emitted = len(stream._events) if hasattr(stream, "_events") else None  # noqa: SLF001
    for _ in range(200):
        await asyncio.sleep(0.01)
        if seen and (emitted is None or len(seen) >= emitted):
            break
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert seen, "the subscriber was never woken"
    assert runtime_info()["worker_gil_entries"] == before
