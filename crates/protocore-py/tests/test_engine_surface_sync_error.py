# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A look at the history that fails loses nothing it was watching.

The engine finds what the host changed in place by looking at the messages it
watches. A message whose instance dictionary holds a key that has no UTF-8
form cannot be told from a message the host did not change; the look says so
(the host is told) and goes on with the others. It does not forget the
messages it had not got to: a change the host makes to any of them still
reaches the engine once the look can be made.
"""
from __future__ import annotations

import gc

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.query import run_has_final_answer
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

COUNT = 12
BAD = "\ud800"


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=1_000_000),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _watched_engine() -> QueryEngine:
    engine = _engine()
    engine.history = [
        Message(role=MessageRole.user if i % 2 == 0 else MessageRole.assistant,
                content_blocks=[TextBlock(text=f"m{i}")], metadata={"k": i, "nested": {"a": [1, 2]}})
        for i in range(COUNT)
    ]
    gc.collect()
    for _ in range(3):
        for message in engine.history:
            message.metadata.get("private")
        run_has_final_answer(engine)
    return engine


def _look_fails(engine: QueryEngine) -> None:
    # The first look after the key is put there may still find nothing but the
    # message handed out; the look that reads it says what is wrong.
    with pytest.raises(UnbuiltError, match="no longer reads as a message"):
        for _ in range(3):
            run_has_final_answer(engine)
        engine.snapshot()


@pytest.mark.parametrize("changed", [1, 4, COUNT - 1])
def test_a_look_that_fails_still_watches_the_other_messages(changed: int) -> None:
    engine = _watched_engine()
    engine.history[2].__dict__[BAD] = 1
    engine.history[changed if changed != 2 else 3].metadata["stamp"] = "x"
    _look_fails(engine)
    # The look fails again while the message is as it is, and the others stay watched.
    engine.history[COUNT - 2].metadata["nested"]["a"].append(3)
    _look_fails(engine)
    del engine.history[2].__dict__[BAD]
    dumped = engine.snapshot()["history"]
    assert dumped[changed]["metadata"]["stamp"] == "x"
    assert dumped[COUNT - 2]["metadata"]["nested"]["a"] == [1, 2, 3]
    assert dumped[0]["metadata"] == {"k": 0, "nested": {"a": [1, 2]}}
    # And the history goes on being watched: the next change is found.
    engine.history[6].metadata["after"] = True
    assert engine.snapshot()["history"][6]["metadata"]["after"] is True
