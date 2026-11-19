# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Which records of a turn reach a logger whose level was assigned without
``setLevel``, asked of the pin and of the wheel.

``logger.level = ...``, ``logger.disabled = ...`` and ``logging.root.level =
...`` do not empty a logger's ``_cache``: ``isEnabledFor`` answers a level it
has an answer for from the cache, and works out one it has none for from the
level as it is now. Each case runs turns that write WARNING records
(``protocore.runtime.query``'s internal gap of a tool round) around such
assignments and answers the records each turn delivered, by logger and level.

Run as a script this module imports ``protocore`` from wherever ``sys.path``
finds it (the pinned checkout when its path is the first argument) and prints
one JSON object; collected by pytest it asks nothing
(``test_bridge_log_levels_assigned.py`` runs it twice and compares).
"""
from __future__ import annotations

import asyncio
import json
import logging
import sys
import warnings

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

QUERY = "protocore.runtime.query"


class Keep(logging.Handler):
    def __init__(self) -> None:
        super().__init__(logging.NOTSET)
        self.seen: list = []

    def emit(self, record: logging.LogRecord) -> None:
        self.seen.append([record.name, record.levelno])


def provider(tool_rounds: int):
    from protocore.contracts.llm import LLMStreamEvent

    class Scripted:
        def __init__(self) -> None:
            self.left = tool_rounds

        async def stream_with_tools(self, request):  # noqa: ANN001, ARG002 - the port's signature
            yield LLMStreamEvent(name="message_start", payload={})
            if self.left:
                self.left -= 1
                cid = f"c{self.left}"
                yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": cid, "tool_name": "add"})
                yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": cid, "final_input": {"a": 1, "b": 2}})
                yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
                return
            yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
            yield LLMStreamEvent(name="content_block_delta", payload={"text": "done"})
            yield LLMStreamEvent(name="content_block_stop", payload={})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

        def count_tokens(self, text, model=None) -> int:  # noqa: ANN001, ARG002
            return max(1, len(text) // 4)

    return Scripted()


def turn(keep: Keep) -> list:
    from protocore import LoopConstants, Message, MessageRole, TextBlock, ToolContext, ToolResult, tool
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    @tool(name="add", description="Add two integers.")
    async def add(context: ToolContext, a: int, b: int) -> ToolResult:
        return ToolResult(tool_call_id="x", content=str(a + b))

    registry = InMemoryToolRegistry()
    registry.register(add())
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=200_000)),
        llm_provider=provider(2),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )

    async def go():
        async for _ in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
            pass

    keep.seen.clear()
    asyncio.run(go())
    return sorted({tuple(r) for r in keep.seen if r[0].startswith("protocore")})


def case(steps) -> list:
    keep = Keep()
    query = logging.getLogger(QUERY)
    root = logging.getLogger()
    saved = (query.level, query.disabled, root.level)
    root.addHandler(keep)
    try:
        out = []
        for step in steps:
            if step == "turn":
                out.append(turn(keep))
            else:
                exec(step, {"logging": logging, "query": query, "root": root})  # noqa: S102 - the case's step
                out.append(step)
        return out
    finally:
        root.removeHandler(keep)
        query.__dict__.pop("_old_cache", None)
        query.setLevel(saved[0])
        query.disabled = saved[1]
        root.setLevel(saved[2])


CASES = {
    # A level the cache has no answer for is worked out from the level now.
    "raised_then_assigned_lower": ["query.setLevel(logging.ERROR)", "turn", "query.level = logging.WARNING", "turn"],
    "fresh_cache_assigned_lower": ["query.setLevel(logging.ERROR)", "query.level = logging.WARNING", "turn"],
    # A level the cache answers keeps its answer.
    "cached_then_assigned_higher": ["query.setLevel(logging.WARNING)", "turn", "query.level = logging.ERROR", "turn"],
    "disabled_by_assignment": ["query.setLevel(logging.WARNING)", "turn", "query.disabled = True", "turn",
                               "query.disabled = False", "turn"],
    "root_level_assigned": ["query.setLevel(logging.NOTSET)", "root.setLevel(logging.ERROR)", "turn",
                            "root.level = logging.WARNING", "turn", "root.setLevel(logging.WARNING)", "turn"],
    # A cache replaced by another dictionary answers from the new one, the
    # old one freed or still alive elsewhere.
    "cache_replaced": ["query.setLevel(logging.ERROR)", "turn",
                       "query._cache = {}; query.level = logging.WARNING", "turn"],
    "cache_replaced_old_alive": ["query.setLevel(logging.ERROR)", "turn",
                                 "query._old_cache = query._cache; query._cache = {}; query.level = logging.WARNING",
                                 "turn", "query.level = logging.ERROR", "turn"],
}


def main() -> None:
    json.dump({name: case(steps) for name, steps in CASES.items()}, sys.stdout, sort_keys=True)


if __name__ == "__main__":
    main()
