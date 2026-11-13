# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The permit a fanned-out child is handed names the run state's budget.

``budget.acquire()`` makes a permit over the budget itself, so the permit
of every child of a delegation batch has ``_budget is
run_state.subagent_tree_budget``.
"""
from __future__ import annotations

from collections.abc import Mapping
from typing import Any

import pytest

from protocore.contracts.llm import LLMStreamEvent
from protocore.contracts.tools import SUBAGENT_TREE_PERMIT_METADATA_KEY, ToolContext
from protocore.contracts.types import ToolResult

from test_dispatch_run_state_sync import _engine, _PathTool, _prose, _run, _ScriptedLLM, _tool_results


class _Delegate(_PathTool):
    is_concurrent_safe = False

    def __init__(self) -> None:
        super().__init__("Agent")
        self.budgets: list[tuple[Any, Any]] = []

    @staticmethod
    def child_run_count(arguments: Mapping[str, Any]) -> int:  # noqa: ARG004
        return 1

    @staticmethod
    def is_background_call(arguments: Mapping[str, Any]) -> bool:  # noqa: ARG004
        return False

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        permit = context.metadata.get(SUBAGENT_TREE_PERMIT_METADATA_KEY)
        state = context.run_state
        self.budgets.append((getattr(permit, "_budget", None), getattr(state, "subagent_tree_budget", None)))
        return ToolResult(tool_call_id="tc", content=f"out:{arguments.get('path')}")


def _two_calls() -> list[LLMStreamEvent]:
    events = [LLMStreamEvent(name="message_start", payload={})]
    for call_id, path in (("c-a", "a"), ("c-b", "b")):
        events += [
            LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": call_id, "tool_name": "Agent"}),
            LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": call_id, "final_input": {"path": path}}),
        ]
    events.append(LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"}))
    return events


@pytest.mark.asyncio
async def test_the_permit_of_a_fanned_out_child_names_the_run_states_budget() -> None:
    tool = _Delegate()
    engine = _engine(_ScriptedLLM([_two_calls(), _prose("done")]), [tool])
    events = await _run(engine, "delegate")
    assert _tool_results(events) == [("c-a", True), ("c-b", True)]
    assert len(tool.budgets) == 2
    for permit_budget, state_budget in tool.budgets:
        assert permit_budget is not None
        assert permit_budget is state_budget
        assert permit_budget is engine.run_state.subagent_tree_budget
