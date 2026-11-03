# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Runs of the engine asked of the pin and of the wheel alike.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> what the run gave (the
events, type and payload, then the engine's state). Collected by pytest it
asks nothing; ``test_engine_surface_turn.py`` runs it twice and compares.
"""
from __future__ import annotations

import sys

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

import asyncio  # noqa: E402
import json  # noqa: E402


def _engine(llm):
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=4096),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _user(text: str):
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


async def _run(engine, message, *, stop_inside: bool = False) -> list:
    out = []
    try:
        async for event in engine.run(message):
            out.append([str(event.type), event.payload,
                        engine._current_turn_task is asyncio.current_task()])
            if stop_inside:
                engine.stop()
    except Exception as exc:  # the answer is what it raised
        out.append(["raised", type(exc).__name__, str(exc)])
    out.append({"state": str(engine.state), "turn_count": engine.turn_count,
                "stop_requested": engine.stop_requested,
                "turn_task_after": engine._current_turn_task is None})
    return out


async def _cases() -> dict:
    from protocore.tests_support.adapters import InMemoryLLMProvider

    answers = {}
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    answers["text_turn"] = await _run(_engine(llm), _user("hello"))
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    answers["text_turn_stop_inside"] = await _run(_engine(llm), _user("hello"), stop_inside=True)
    answers["continuation_of_nothing"] = await _run(_engine(InMemoryLLMProvider()), None)
    return answers


if __name__ == "__main__":
    print(json.dumps(asyncio.run(_cases()), sort_keys=True, default=str))
