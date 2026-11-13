# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``_drive_one_stream`` fills the host's own accumulator as it goes.

The reference mutates ``result`` in place on every delta, so whoever
iterates the generator reads the result so far between its events. The
native drive writes into the same object the host holds, not a copy put
back at the end.
"""
from __future__ import annotations

from typing import Any

from protocore.contracts.llm import ProviderDelta, ProviderDeltaKind
from protocore.contracts.types import Message, MessageRole, TextBlock


def _engine(deltas: list[ProviderDelta]) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    class Scripted(InMemoryLLMProvider):
        async def stream_with_tools(self, request: Any) -> Any:
            for delta in deltas:
                yield delta

    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
            tool_rules_mark_key="k", rc=LoopConstants(model_context_window=4_096),
        ),
        llm_provider=Scripted(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]))
    return engine


async def test_the_host_reads_the_result_so_far_between_events() -> None:
    from protocore.runtime.query import (
        _drive_one_stream,
        _rebuild_context_for_recovery,
        _StreamAttemptResult,
    )

    fragments = [f"part-{i} " for i in range(6)]
    deltas = [ProviderDelta(kind=ProviderDeltaKind.thinking, content="why ")]
    deltas += [ProviderDelta(kind=ProviderDeltaKind.text, content=f) for f in fragments]
    deltas.append(ProviderDelta(kind=ProviderDeltaKind.finish, finish_reason="stop"))
    engine = _engine(deltas)
    context = await _rebuild_context_for_recovery(engine)
    result = _StreamAttemptResult()
    seen: list[tuple[str, str, str | None]] = []
    sent = ""
    async for event in _drive_one_stream(engine, context, result):
        delta = event.payload.get("delta") or {}
        if delta.get("type") == "text_delta":
            sent += delta["text"]
            seen.append((sent, result.text_buffer, result.finish_reason))
        elif event.type.value == "content_block_delta":
            # The thinking delta is in the buffer by the time its event is out.
            assert result.reasoning_buffer == "why "
    assert seen, "no text delta came out"
    for emitted, buffer, finish in seen:
        # Every text the host was shown is already in the buffer it reads,
        # and nothing has finished the stream yet.
        assert buffer.startswith(emitted)
        assert finish is None
    assert result.text_buffer == "".join(fragments)
    assert result.finish_reason == "stop"
