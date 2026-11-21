# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a turn that compacts the history leaves alive of the messages it took out: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by
pytest it asks nothing; ``test_engine_surface_history_release.py`` runs it on
the reference interpreter and on the wheel and compares.

On the pin the history is a list of the host's objects: a compaction that
replaces old messages with a summary drops the list's references, so after
``gc.collect()`` a ``weakref`` to such a message is dead - read by the host
before the turn or not, named by the persisted marker or not - while one
still in the history is alive. (While the turn runs, the pin's frame of the
compaction may still hold the old list; that is not asked.)
"""
from __future__ import annotations

import asyncio
import gc
import json
import sys
import weakref
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def engine(llm: Any) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
                                                  InMemorySkillStore, InMemoryToolRegistry)

    rc = LoopConstants(model_context_window=4_096, compaction_trigger_ratio=0.5, compaction_keep_recent_turns=1)
    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m", rc=rc),
        llm_provider=llm, tool_registry=InMemoryToolRegistry(), event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore(),
    )


def compacted(read_first: bool, marker: bool) -> dict:
    from protocore.contracts.types import Message, MessageRole, TextBlock
    from protocore.runtime.events import EventType
    from protocore.tests_support.adapters import InMemoryLLMProvider

    llm = InMemoryLLMProvider()
    llm.queue_response(text='{"summary":"old answer"}')
    llm.queue_response(text="post-compaction reply")
    e = engine(llm)
    old = [Message(role=MessageRole.user, content_blocks=[TextBlock(text="first " + "u" * 3000)]),
           Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="a" * 10_000)])]
    e.history = old
    if read_first:
        list(e.history)
    if marker:
        e.note_history_persisted(list(e.history))
    refs = [weakref.ref(m) for m in e.history]
    del old
    kinds: list = []

    async def run() -> None:
        async for event in e.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="continue")])):
            kinds.append(event.type)

    asyncio.run(run())
    gc.collect()
    ids = {id(m) for m in e.history}
    marker_refs = e.persisted_history_marker
    return {
        "alive": [r() is not None for r in refs],
        "in history": [r() is not None and id(r()) in ids for r in refs],
        "compacted": EventType.COMPACTION_COMPLETED in kinds,
        "marker refs alive": None if marker_refs is None else [r() is not None for r in marker_refs],
    }


def ask() -> dict:
    out: dict = {}
    for read_first in (False, True):
        for marker in (False, True):
            out[f"compacted read_first={read_first} marker={marker}"] = compacted(read_first, marker)
    return out


if __name__ == "__main__":
    print(json.dumps(ask(), sort_keys=True, default=str))
