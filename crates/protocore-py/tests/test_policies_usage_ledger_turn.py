# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""With the usage ledger on, a turn writes a row per inference and says so.

``commit_usage`` appends to ``engine.usage_rows``, calls the host's
``persist_correctness(engine)`` when there is one, and the turn yields
``usage_committed`` with the row; with the ledger off nothing is written.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.events import EventType
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(on: bool) -> QueryEngine:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hello")
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=65_536, usage_ledger_enabled=on),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _run(engine: QueryEngine) -> list:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    return [event async for event in engine.run(message)]


@pytest.mark.asyncio
async def test_an_inference_writes_a_row_and_persists_it() -> None:
    engine = _engine(True)
    persisted: list = []
    engine.persist_correctness = lambda eng: persisted.append(len(eng.usage_rows))  # type: ignore[attr-defined]
    events = await _run(engine)
    committed = [e for e in events if e.type is EventType.USAGE_COMMITTED]
    assert len(committed) == 1
    assert committed[0].payload["kind"] == "inference"
    assert committed[0].payload["seq"] == 1
    assert [row.kind for row in engine.usage_rows] == ["inference"]
    assert persisted == [1]
    assert engine.snapshot()["usage_rows"][0]["kind"] == "inference"


@pytest.mark.asyncio
async def test_the_ledger_off_writes_nothing() -> None:
    engine = _engine(False)
    events = await _run(engine)
    assert not [e for e in events if e.type is EventType.USAGE_COMMITTED]
    assert list(engine.usage_rows) == []
