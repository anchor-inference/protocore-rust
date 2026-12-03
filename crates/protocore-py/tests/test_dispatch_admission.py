# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""One admission of tool calls, through the binding.

A message the output cap cut used to run every complete call it held through
a recovery that never asked the per-message limit, nor the run's remaining
budget. Both entries into dispatch are held to one admission now; the count a
message spent travels in the run's snapshot; a policy object of the core's set
the host changed runs in the turn in place of the core's.
"""
from __future__ import annotations

from collections.abc import AsyncIterator
from typing import Any

import pytest

from protocore.contracts.llm import LLMRequest, LLMStreamEvent
from protocore.contracts import runtime_constants as _rc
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
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Note(Tool):
    is_concurrent_safe = False
    is_destructive = False

    def __init__(self) -> None:
        self.invocations = 0

    @property
    def name(self) -> str:
        return "Note"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Note",
            description="record a note",
            parameters=ToolParameterSchema(properties={"v": {"type": "string"}}, required=[]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:  # noqa: ARG002
        self.invocations += 1
        return ToolResult(tool_call_id="tc", content="noted")


def _fan_out(count: int, *, cut: bool, stop: str) -> list[LLMStreamEvent]:
    events = [LLMStreamEvent(name="message_start", payload={})]
    calls = [(f"n-{i}", False) for i in range(count)] + ([("n-cut", True)] if cut else [])
    for call_id, truncated in calls:
        events.append(LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": call_id, "tool_name": "Note"}))
        events.append(
            LLMStreamEvent(
                name="tool_use_stop",
                payload={
                    "tool_call_id": call_id,
                    "final_input": {"v": "x"},
                    "truncated_by_output_cap": truncated and stop == "length",
                    "args_partial_truncated": truncated,
                },
            )
        )
    events.append(LLMStreamEvent(name="message_stop", payload={"stop_reason": stop}))
    return events


def _answer() -> list[LLMStreamEvent]:
    return [
        LLMStreamEvent(name="message_start", payload={}),
        LLMStreamEvent(name="content_block_start", payload={"kind": "text"}),
        LLMStreamEvent(name="content_block_delta", payload={"text": "done"}),
        LLMStreamEvent(name="content_block_stop", payload={}),
        LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"}),
    ]


class _Scripted:
    def __init__(self, *streams: list[LLMStreamEvent]) -> None:
        self.streams = list(streams)
        self.calls = 0

    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:  # noqa: ARG002
        self.calls += 1
        for event in self.streams.pop(0):
            yield event

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine(llm: _Scripted, note: _Note, **rc: Any) -> QueryEngine:
    registry = InMemoryToolRegistry()
    registry.register(note)
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-admission",
            tenant_id="tenant-test",
            session_id="sess",
            model_name="m",
            rc=LoopConstants(model_context_window=100_000, tool_surface_forced_pins=("Note",), **rc),
        ),
        llm_provider=llm,  # type: ignore[arg-type]
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _run(engine: QueryEngine) -> list[Any]:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="note")])
    return [event async for event in engine.run(message)]


def _results(engine: QueryEngine) -> list[Any]:
    return [
        block
        for message in engine.history
        for block in message.content_blocks
        if type(block).__name__ == "ToolResultBlock"
    ]


@pytest.mark.asyncio
async def test_a_length_cut_fan_out_runs_no_more_than_the_per_message_limit() -> None:
    note = _Note()
    llm = _Scripted(_fan_out(30, cut=True, stop="length"), _answer())
    # The stream is read to its end: what the admission does with the whole
    # message is what is asked here (the cut that stops the read is
    # test_stream_cut_provider.py's).
    engine = _engine(llm, note, max_tool_calls_per_turn=4, stream_tool_call_cut_enabled=False)
    await _run(engine)
    assert note.invocations == 4
    results = _results(engine)
    assert len(results) == 31
    assert results[4].content == "Not run: per-message tool call limit (4) reached."
    # A cut fan-out is closed as a message, not resumed: two requests, no more.
    assert llm.calls == 2


@pytest.mark.asyncio
async def test_a_batch_is_trimmed_to_what_the_run_budget_has_left() -> None:
    note = _Note()
    llm = _Scripted(_fan_out(6, cut=False, stop="tool_use"), _answer(), _answer())
    engine = _engine(llm, note, leader_tool_call_soft_cap=2, stream_tool_call_cut_enabled=False)
    await _run(engine)
    assert note.invocations == 2
    refused = [r.content for r in _results(engine) if r.is_error]
    assert refused == ["Not run: tool-call budget for this run is spent."] * 4


@pytest.mark.asyncio
async def test_the_message_count_is_in_the_snapshot_and_restored() -> None:
    engine = _engine(_Scripted(), _Note(), max_tool_calls_per_turn=3)
    engine._message_calls_admitted = 3
    engine._message_calls_carried = True
    snapshot = engine.snapshot()
    assert snapshot["message_calls_admitted"] == 3
    assert snapshot["message_calls_carried"] is True
    restored = _engine(_Scripted(), _Note(), max_tool_calls_per_turn=3)
    await restored.resume_from_snapshot(snapshot)
    assert restored._message_calls_admitted == 3
    assert restored._message_calls_carried is True


def test_the_admission_names_read_what_the_pin_reads() -> None:
    from protocore.runtime import query as q
    from protocore.runtime.turn_policies import truncated_tool_call as t

    engine = _engine(_Scripted(), _Note(), max_tool_calls_per_turn=2)
    from protocore.contracts.types import ToolCall

    calls = [ToolCall(id=str(i), name="Note", arguments={}) for i in range(4)]
    assert q._calls_not_admitted(engine, calls, whole_message=False) == {
        "2": t.NOT_ADMITTED_PER_MESSAGE,
        "3": t.NOT_ADMITTED_PER_MESSAGE,
    }
    assert engine._message_calls_admitted == 2
    assert q._tool_calls_left_in_budget(engine) is None or q._tool_calls_left_in_budget(engine) >= 0


def test_a_text_the_host_blanked_reads_as_its_default() -> None:
    override_text = _rc.override_text
    rc = LoopConstants(tool_call_per_message_refusal_text="  ")
    assert override_text(rc, "tool_call_per_message_refusal_text") == (
        "Not run: per-message tool call limit ({limit}) reached."
    )
    rc = LoopConstants(tool_call_per_message_refusal_text="No more.")
    assert override_text(rc, "tool_call_per_message_refusal_text") == "No more."
    assert override_text(object(), "tool_call_budget_refusal_text") == (
        "Not run: tool-call budget for this run is spent."
    )
