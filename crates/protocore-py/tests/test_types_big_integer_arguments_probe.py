# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The arguments of a tool call the model wrote, run by a turn: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_big_integer_markers.py`` runs it on the reference
interpreter and on the wheel and compares.

A turn runs a tool whose arguments hold an integer of any size, and one whose
arguments hold a dictionary shaped like the wheel's stand-in for one, which is
what a model can write. The tool is handed what the model wrote, the history
carries it as text, and the next call of the same tool is fingerprinted by it.
"""
from __future__ import annotations

import asyncio
import json
import sys
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

HUGE = (1 << 16600) + 7

ARGUMENTS = {
    "an integer": {"n": 2**70, "m": -(2**80), "list": [2**65, {"k": 2**66}]},
    "a huge integer": {"n": HUGE},
    "a lookalike": {"a": {"$protocore.int": "12"}, "b": {"$protocore.int": "x"}, "c": {"$protocore.int": "[1,2]"}},
    "a lookalike of a number": {"a": {"$protocore.int": "123456789012345678901"}},
    "both": {"i": 2**70, "a": {"$protocore.int": "123456789012345678901"}, "e": {"$protocore.dict": {"x": 1}}},
}


def plain(value: Any) -> Any:
    if isinstance(value, bool) or value is None or isinstance(value, str):
        return value
    if isinstance(value, int):
        return f"int:{value}" if value.bit_length() < 10_000 else f"int:<{value.bit_length()} bits, low {value % 10**9}>"
    if isinstance(value, float):
        return f"float:{value!r}"
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    return repr(value)[:60]


async def turn(arguments: dict) -> Any:
    from protocore.contracts.llm import LLMStreamEvent
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.tools import Tool
    from protocore.contracts.types import (
        Message,
        MessageRole,
        TextBlock,
        ToolDefinition,
        ToolParameterSchema,
        ToolResult,
        ToolUseBlock,
    )
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    seen: list = []

    class Echo(Tool):
        is_concurrent_safe = True
        is_destructive = False

        @property
        def name(self) -> str:
            return "Echo"

        @property
        def definition(self) -> ToolDefinition:
            return ToolDefinition(name="Echo", description="echo", parameters=ToolParameterSchema(properties={}, required=[]))

        async def invoke(self, context: Any, arguments: dict[str, Any]) -> ToolResult:
            seen.append(plain(arguments))
            return ToolResult(tool_call_id="tc", content="ok")

    class Scripted:
        def __init__(self) -> None:
            self.round = 0

        async def stream_with_tools(self, request: Any):  # noqa: ANN202
            self.round += 1
            if self.round == 1:
                yield LLMStreamEvent(name="message_start", payload={})
                yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": "c1", "tool_name": "Echo"})
                yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": "c1", "final_input": arguments})
                yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
            else:
                yield LLMStreamEvent(name="message_start", payload={})
                yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
                yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
                yield LLMStreamEvent(name="content_block_stop", payload={})
                yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

        def count_tokens(self, text: str, model: Any = None) -> int:
            return max(1, len(text) // 4)

    registry = InMemoryToolRegistry()
    registry.register(Echo())
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=8192, tool_surface_forced_pins=("Echo",))),
        llm_provider=Scripted(), tool_registry=registry, event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())
    events = [e async for e in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")]))]
    texts = [block.arguments_json for m in engine.history for block in m.content_blocks if isinstance(block, ToolUseBlock)]
    snapshot_args = [
        [b.get("arguments_json") for b in m.get("content_blocks", []) if b.get("kind") == "tool_use"]
        for m in engine.snapshot()["history"]
    ]
    return {"tool saw": seen, "history text": texts, "snapshot text": [x for x in snapshot_args if x],
            "events": sorted({str(getattr(e, "type", e)) for e in events})}


def main() -> dict:
    out: dict = {}
    for name, arguments in ARGUMENTS.items():
        try:
            out[name] = {"value": asyncio.run(turn(arguments))}
        except Exception as error:  # noqa: BLE001
            out[name] = {"raised": type(error).__name__}
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
