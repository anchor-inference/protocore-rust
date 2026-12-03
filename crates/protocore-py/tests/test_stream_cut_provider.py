# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A stream the run stops reading is closed as a stream cut, by the turn itself.

The pin's scenario ``test_stream_tool_call_cut.py`` asserts that a response
body is closed by the end of a run; that moment is the loop's (the finalizer
chain of the response's async generators takes one loop iteration for each
link, and the native turn makes fewer iterations than the pin), see the silent
difference 15 of ``docs/native.md``. What holds, and what this asserts: the
turn closes the provider's stream itself, once, under ``stream_cut_notice()``
with the finish it gives the message (``tool_use`` for the tool-call cut,
``length`` for the reasoning-only one), before the calls it kept are answered;
what the provider recorded on the notice is charged to the run; the events
and hooks of the message carry ``stream_cut``.
"""
from __future__ import annotations

import asyncio
from typing import Any

import pytest

from protocore.contracts.llm import ProviderDelta, ProviderDeltaKind, stream_cut_notice
from protocore.contracts.middleware import RegistrationKind
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import HookEvent, Message, MessageRole, TextBlock
from protocore.hooks import HookManager
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

K = ProviderDeltaKind


class Provider(InMemoryLLMProvider):
    """Streams scripted deltas; records how its generator was closed."""

    def __init__(self, first: list[ProviderDelta], second: list[ProviderDelta], order: list[Any], recorded: dict[str, Any] | None):
        super().__init__()
        self._streams = [first, second]
        self._order = order
        self._recorded = recorded

    async def stream_with_tools(self, request):  # noqa: ANN001
        deltas = self._streams.pop(0)
        self._order.append(("request", request.close_finished_tool_calls_after))
        try:
            for delta in deltas:
                yield delta
        finally:
            notice = stream_cut_notice()
            self._order.append(
                ("closed", None if notice is None else notice.finish_reason, notice is not None)
            )
            if notice is not None and self._recorded is not None:
                notice.usage = dict(self._recorded)
                notice.estimated = False


def _calls(count: int) -> list[ProviderDelta]:
    out: list[ProviderDelta] = []
    for i in range(count):
        out.append(ProviderDelta(kind=K.tool_use_start, tool_call_id=f"c{i}", tool_name="Note"))
        out.append(ProviderDelta(kind=K.tool_use_input, tool_call_id=f"c{i}", tool_input_delta='{"v": "%d"}' % i))
        out.append(
            ProviderDelta(
                kind=K.tool_use_stop,
                tool_call_id=f"c{i}",
                tool_name="Note",
                tool_input_final={"v": str(i)},
                is_block_end=True,
            )
        )
    return out


def _answer() -> list[ProviderDelta]:
    return [
        ProviderDelta(kind=K.text, content="done"),
        ProviderDelta(kind=K.usage, usage={"input_tokens": 10, "output_tokens": 1}),
        ProviderDelta(kind=K.finish, finish_reason="stop"),  # type: ignore[arg-type]
    ]


def _run(first: list[ProviderDelta], recorded: dict[str, Any] | None, **rc: Any) -> dict[str, Any]:
    order: list[Any] = []
    payloads: dict[str, dict[str, Any]] = {}
    registry = HookManager()
    for point in (HookEvent.response_received, HookEvent.turn_end):
        registry.register(
            point,
            RegistrationKind.observe,
            lambda ctx, point=point: payloads.setdefault(point.value, dict(ctx.payload)),
            owner="audit",
        )
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=200_000, typed_hooks_enabled=True, **rc),
        ),
        llm_provider=Provider(first, _answer(), order, recorded),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        lifecycle_hooks=registry,
    )

    async def go() -> list[Any]:
        events = []
        async for event in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
            events.append(event)
            if event.type.value == "tool_result":
                order.append(("tool_result",))
        return events

    events = asyncio.run(go())
    return {"events": events, "order": order, "payloads": payloads, "engine": engine}


def test_a_message_past_its_room_is_closed_as_a_cut_before_its_calls_are_answered() -> None:
    run = _run(_calls(6), {"input_tokens": 700, "output_tokens": 2000}, max_tool_calls_per_turn=2)
    order = run["order"]
    # The request carries the hint: the room of the message.
    assert order[0] == ("request", 2)
    closed = [entry for entry in order if entry[0] == "closed"]
    assert closed[0] == ("closed", "tool_use", True)
    assert order.index(closed[0]) < order.index(("tool_result",))
    # The second message is not a cut one: it is read to its end, and says nothing.
    assert closed[1] == ("closed", None, False)
    cuts = [event.payload for event in run["events"] if event.type.value == "tool_call_stream_cut"]
    assert [(p["kept"], p["room"], p["refused"]) for p in cuts] == [(3, 2, 1)]
    stops = [event.payload for event in run["events"] if event.type.value == "message_stop"]
    assert stops[0].get("stream_cut") is True and "stream_cut" not in stops[-1]
    assert run["payloads"]["response_received"]["stream_cut"] is True
    assert run["payloads"]["response_received"]["finish_reason"] == "tool_use"
    assert run["payloads"]["response_received"]["tool_call_count"] == 3
    # What the provider recorded on the notice is what the run is charged.
    usage = run["engine"].total_usage
    assert (usage.input_tokens, usage.output_tokens) == (700 + 10, 2000 + 1)


def test_a_message_the_provider_recorded_nothing_for_is_charged_the_runs_estimate() -> None:
    run = _run(_calls(6), None, max_tool_calls_per_turn=2)
    usage = run["engine"].total_usage
    assert usage.output_tokens > 1
    assert usage.input_tokens > 10


def test_a_message_within_its_room_is_read_to_its_end() -> None:
    first = [*_calls(2), ProviderDelta(kind=K.finish, finish_reason="tool_use")]  # type: ignore[arg-type]
    run = _run(first, {"input_tokens": 700, "output_tokens": 2000}, max_tool_calls_per_turn=4)
    assert run["order"][0] == ("request", 4)
    assert [entry for entry in run["order"] if entry[0] == "closed"][0] == ("closed", None, False)
    assert not [e for e in run["events"] if e.type.value == "tool_call_stream_cut"]
    assert "stream_cut" not in run["payloads"]["response_received"]


def test_the_setting_off_asks_for_no_hint_and_reads_every_stream_to_its_end() -> None:
    run = _run(_calls(6), None, max_tool_calls_per_turn=2, stream_tool_call_cut_enabled=False)
    assert run["order"][0] == ("request", None)
    assert [entry for entry in run["order"] if entry[0] == "closed"][0] == ("closed", None, False)
    assert not [e for e in run["events"] if e.type.value == "tool_call_stream_cut"]


@pytest.mark.parametrize("thinking_only", [True])
def test_a_message_that_only_reasoned_to_its_limit_is_closed_as_a_cut_and_retried(thinking_only: bool) -> None:
    reasoning = [ProviderDelta(kind=K.thinking, content="think " * 60) for _ in range(12)]
    first = reasoning
    order: list[Any] = []
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(
                model_context_window=8192,
                reasoning_only_stream_cut_ratio=0.1,
                typed_hooks_enabled=True,
            ),
        ),
        llm_provider=Provider(first, _answer(), order, {"input_tokens": 50, "output_tokens": 300}),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.apply_live_controls(thinking_enabled=True, reasoning_effort="high")

    async def go() -> list[Any]:
        return [e async for e in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")]))]

    events = asyncio.run(go())
    closed = [entry for entry in order if entry[0] == "closed"]
    assert closed[0] == ("closed", "length", True)
    retries = [
        e.payload for e in events if e.type.value == "state_changed" and e.payload.get("reason") == "reasoning_length_cut_retry"
    ]
    assert retries and retries[0]["stream_cut_reason"] == "reasoning_only"
    # The note that says the output limit was reached is not put in: it was not.
    texts = [
        block.text
        for message in engine.history
        for block in message.content_blocks
        if getattr(block, "text", None) and message.role is MessageRole.user
    ]
    assert texts == ["go"]
