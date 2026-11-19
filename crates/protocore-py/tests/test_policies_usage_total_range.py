# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A run's usage total is held to the range its own snapshot resumes from.

One usage report is held to ``2**53 - 1`` (deviation 16 of
``docs/native.md``), and so is a run's total: a run whose next report would
count past it ends that attempt with ``OverflowError``, nothing added, so every
total a run reaches is one ``resume_from_snapshot`` takes back (deviation 13).
"""
from __future__ import annotations

import asyncio
from typing import Any

from test_engine_surface_counter_range import LIMIT, _drain, _engine_with, _go


class _TwoCalls:
    """A tool round reporting ``LIMIT`` input tokens, then an answer reporting one more."""

    def __init__(self) -> None:
        self.calls = 0

    async def stream_with_tools(self, request: Any):  # noqa: ARG002
        from protocore.contracts.llm import LLMStreamEvent

        self.calls += 1
        yield LLMStreamEvent(name="message_start", payload={})
        if self.calls == 1:
            yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": "c1", "tool_name": "missing"})
            yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": "c1", "final_input": {}})
            yield LLMStreamEvent(name="usage", payload={"input_tokens": LIMIT})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
            return
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="usage", payload={"input_tokens": 1})
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    def count_tokens(self, text: str, model: str | None = None) -> int:  # noqa: ARG002
        return max(1, len(text) // 4)


def test_a_total_past_the_range_is_refused_and_the_snapshot_resumes() -> None:
    engine = _engine_with(_TwoCalls())
    try:
        events = asyncio.run(_drain(engine.run(_go())))
        said = repr([e.payload for e in events if str(e.type.value) == "error"])
    except BaseException as exc:  # noqa: BLE001 - a panic is a BaseException
        said = f"{type(exc).__name__}: {exc}"
    assert "PanicException" not in said, said
    assert "the most a native engine counts" in said, said
    assert engine.total_usage.input_tokens == LIMIT
    snapshot = engine.snapshot()
    fresh = _engine_with(_TwoCalls())
    asyncio.run(fresh.resume_from_snapshot(snapshot))
    assert fresh.total_usage.input_tokens == LIMIT
