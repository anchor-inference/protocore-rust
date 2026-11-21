# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host appends to a queue list it assigned from another OS thread: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object per way the turn is polled: case name
-> what the turn placed and what is left. Collected by pytest it asks
nothing; ``test_engine_surface_queue_threads.py`` runs it on the reference
interpreter and on the wheel and compares.

On the pin an item another thread appended to the list before the turn read
the queue is what the turn places or leaves queued: the turn reads
``engine._steer_queue`` when it places. Each thread here is joined before
the turn goes on (at an event, or inside ``reload_live_control``, the
host's hook right before the steer placement), so its append comes first.
"""
from __future__ import annotations

import asyncio
import json
import sys
import threading

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime import live_control
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (InMemoryBlobStore, InMemoryEventStream,
                                              InMemoryHookManager, InMemoryLLMProvider, InMemorySkillStore,
                                              InMemoryToolRegistry)
from protocore.contracts.tools import ToolContext
from protocore.contracts.types import ToolResult

try:
    import protocore._rs.native as native
    force = getattr(native, "_inline_max_history", None)
except ImportError:
    force = None


def item(kind, item_id, text):
    return live_control.new_queued_prompt(kind, text, item_id=item_id).to_dict()


def engine(responses=2, tool=False):
    llm = InMemoryLLMProvider()
    registry = InMemoryToolRegistry()
    if tool:
        from protocore import tool as tool_deco  # noqa: PLC0415

        @tool_deco(name="noop", description="noop")
        async def noop(context: ToolContext) -> ToolResult:
            return ToolResult(tool_call_id="", content="ok")
        registry.register(noop())
        llm.queue_tool_call_response(tool_call_id="c1", tool_name="noop", tool_input={})
    for i in range(responses):
        llm.queue_response(text=f"answer {i}")
    return QueryEngine(
        config=QueryEngineConfig(run_id="run-1", tenant_id="t", account_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=65_536, steer_follow_up_enabled=True)),
        llm_provider=llm, tool_registry=registry, event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())


async def run(e, during=None):
    async for _ in e.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])):
        if during is not None:
            during()
            during = None


def texts(e):
    return [m.text for m in e.history]


def cases():
    out = {}
    e = engine()
    q = []
    e._follow_up_queue = q
    asyncio.run(run(e, lambda: q.append(item("follow_up", "f1", "one more"))))
    out["appended by the consumer"] = {"history": texts(e), "left": [i["id"] for i in e._follow_up_queue]}

    e = engine()
    q = []
    e._follow_up_queue = q

    def joined():
        t = threading.Thread(target=lambda: q.append(item("follow_up", "f2", "from a thread")))
        t.start()
        t.join()
    asyncio.run(run(e, joined))
    out["another thread, joined at an event"] = {"history": texts(e), "left": [i["id"] for i in e._follow_up_queue]}

    e = engine(tool=True)
    q = [item("steer", "s0", "first")]
    e._steer_queue = q

    async def reload_live_control(eng, q=q, calls={"n": 0}):
        calls["n"] += 1
        if calls["n"] == 1:
            t = threading.Thread(target=lambda: q.append(item("steer", "s1", "from a thread")))
            t.start()
            t.join()
    e.reload_live_control = reload_live_control
    asyncio.run(run(e))
    out["thread in reload_live_control"] = {"history": texts(e), "left": [i["id"] for i in e._steer_queue],
                                            "q": [i["id"] for i in q], "is q": e._steer_queue is q}
    return out


if __name__ == "__main__":
    paths = [None] if force is None else [3072, 0]
    for limit in paths:
        if limit is not None:
            force(limit)
        print(json.dumps({"path": "pin" if limit is None else ("consumer" if limit else "runtime"),
                          "cases": cases()}, sort_keys=True))
