# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host's tool past its deadline is cancelled once, as by ``wait_for``.

``asyncio.wait_for`` cancels the call at the deadline and waits for it to
wind down; a tool that cleans up after the cancellation is not cancelled a
second time while it does.
"""
from __future__ import annotations

import asyncio
from typing import Any

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import ToolDefinition, ToolParameterSchema, ToolResult

from test_dispatch_run_state_sync import _engine, _prose, _run, _ScriptedLLM, _tool_call, _tool_results


class _SlowToClean(Tool):
    def __init__(self) -> None:
        self.cancellations = 0
        self.cleaned = False

    @property
    def name(self) -> str:
        return "Slow"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Slow",
            description="takes its time",
            parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=[]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:  # noqa: ARG002
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            self.cancellations += 1
            try:
                await asyncio.sleep(0.5)
            except asyncio.CancelledError:
                self.cancellations += 1
            self.cleaned = True
            raise
        return ToolResult(tool_call_id="tc", content="never")


@pytest.mark.asyncio
async def test_a_tool_past_its_deadline_is_cancelled_once() -> None:
    tool = _SlowToClean()
    llm = _ScriptedLLM([_tool_call("c-s", "Slow", "x"), _prose("done")])
    engine = _engine(llm, [tool], rc=LoopConstants(model_context_window=8_192, tool_timeout_seconds=1))
    events = await _run(engine, "go")
    assert _tool_results(events) == [("c-s", False)]
    assert tool.cleaned
    assert tool.cancellations == 1
