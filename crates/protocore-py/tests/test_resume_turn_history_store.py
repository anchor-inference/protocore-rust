# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A turn hands a session history store what changed, as ``persist_history`` does.

The store put on the engine (``persist_history_delta`` or
``persist_session_history``) is called by the turn at turn start, on the
consuming task, with the host's own message objects: the first hand-over of
a run is a rewrite, the next names only what was appended.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(llm: InMemoryLLMProvider) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=65_536),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _run(engine: QueryEngine, text: str) -> None:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])
    async for _ in engine.run(message):
        pass


@pytest.mark.asyncio
async def test_the_store_is_handed_a_rewrite_then_what_was_appended() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="first answer")
    llm.queue_response(text="second answer")
    engine = _engine(llm)
    deltas: list = []
    engine.persist_history_delta = lambda eng, delta: deltas.append(delta)  # type: ignore[attr-defined]

    await _run(engine, "first")
    engine.rearm()
    await _run(engine, "second")

    assert [d.rewritten for d in deltas] == [True, False]
    assert [m.text for m in deltas[1].appended][-1] == "second"
    # The host's own objects are handed over.
    assert deltas[1].history[-1] is engine.history[len(deltas[1].history) - 1]


@pytest.mark.asyncio
async def test_a_whole_history_writer_is_called_with_the_engine() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="answer")
    engine = _engine(llm)
    seen: list = []
    engine.persist_session_history = lambda eng: seen.append(eng)  # type: ignore[attr-defined]
    await _run(engine, "hello")
    assert seen and seen[0] is engine
