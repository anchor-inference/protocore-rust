# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A call of the host that does not suspend costs a branch of a gather no round of the loop.

The reference's gather makes each branch a task, and a task awaits a coroutine
of the host that never suspends (an in-memory store's ``put``) without giving
the loop back: every branch reaches its first real suspension before the next
branch runs at all. A compaction batch is such a gather - per unit a read of
the store, a write to it, then the summariser - so with the pin's in-memory
blob store, written in Python, the batch's summariser calls are all in flight
at once, as wide as ``compaction_summariser_parallelism``.

The native branches make those calls as tasks of the host. Started from the
consumer's poll, such a task runs eagerly to its first suspension and a call
that ends there is answered within the same poll; a branch with one store call
more than its sibling is otherwise a round of the loop behind it, and the
sibling's summariser call is over before its own starts.

Only a turn its consumer polls (`rt/turn_task.rs`) runs a branch's calls in
the consumer's step; a turn on the runtime alone keeps the order of
`docs/native/bridge.md`, "Where it stopped", and is not tested here.
"""
from __future__ import annotations

import asyncio
from dataclasses import dataclass, field
from typing import Any

import pytest

from protocore.contracts.llm import LLMRequest
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import (
    Message,
    MessageRole,
    StopReason,
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResult,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Summariser(InMemoryLLMProvider):
    """The compaction provider, with the widest the batch ever got recorded."""

    def __init__(self) -> None:
        super().__init__()
        self.peak_in_flight = 0
        self._in_flight = 0

    async def complete_text(self, request: LLMRequest) -> Any:
        self._in_flight += 1
        self.peak_in_flight = max(self.peak_in_flight, self._in_flight)
        try:
            await asyncio.sleep(0)
            self.queue_response(text="## Progress\nthe old turns, summarised")
            return await super().complete_text(request)
        finally:
            self._in_flight -= 1


@dataclass
class _Note(Tool):
    content: str = "R" * 4_000
    calls: list[dict[str, Any]] = field(default_factory=list)

    @property
    def name(self) -> str:
        return "Note"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Note",
            description="record a note",
            parameters=ToolParameterSchema(properties={"v": {"type": "string"}}),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self.calls.append(dict(arguments))
        return ToolResult(tool_call_id="", content=self.content)


def _engine(llm: InMemoryLLMProvider, summariser: _Summariser, tool: _Note) -> QueryEngine:
    registry = InMemoryToolRegistry()
    registry.register(tool)
    rc = LoopConstants(
        model_context_window=2_048,
        request_context_safety_tokens=0,
        compaction_trigger_ratio=0.4,
        compaction_emergency_ratio=0.6,
        compaction_keep_recent_turns=2,
        compaction_fold_min_messages=4,
        compaction_fold_min_tokens=0,
        compaction_fold_keep_operator_turns=1,
        compaction_fold_max_spans_per_pass=4,
        compaction_summariser_parallelism=2,
        compaction_summary_group_max_tokens=0,
    )
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-eager",
            tenant_id="tenant-eager",
            account_id="tenant-eager",
            session_id="sess-eager",
            model_name="eager-model",
            rc=rc,
        ),
        llm_provider=llm,
        compaction_provider=summariser,
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


@pytest.mark.turn_paths("consumer")
async def test_summariser_calls_of_a_batch_overlap_over_a_python_blob_store(turn_path) -> None:
    llm = InMemoryLLMProvider()
    summariser = _Summariser()
    tool = _Note()
    engine = _engine(llm, summariser, tool)
    # The pin's Python store, not a native twin: every read and write of a
    # unit is a call of the host from a branch of the batch.
    assert InMemoryBlobStore.__module__ == "protocore.tests_support.adapters"
    for index in range(12):
        if index:
            engine.rearm()
        llm.queue_tool_call_response(tool_call_id=f"call-{index}", tool_name="Note", tool_input={"v": str(index)})
        llm.queue_response(
            text=f"answer {index}: " + "prose that is long enough to be worth summarising " * 8,
            stop_reason=StopReason.end_turn,
        )
        message = Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"step {index}: keep going")])
        _ = [event async for event in engine.run(message)]
    assert summariser.calls, "no summariser call: the scenario no longer reaches the second tier"
    assert summariser.peak_in_flight == 2
