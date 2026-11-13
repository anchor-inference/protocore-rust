# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``_persist_snapshot`` serialises through ``asyncio.to_thread`` looked up on
the facade module's ``asyncio`` when it runs, so a test that replaces it
counts the call, on the wheel."""
from __future__ import annotations

import asyncio

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="k",
            rc=LoopConstants(),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_a_replaced_to_thread_serialises_the_persisted_snapshot(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    asyncio.run(_persist_through_a_replaced_to_thread(monkeypatch))


async def _persist_through_a_replaced_to_thread(monkeypatch: pytest.MonkeyPatch) -> None:
    engine = _engine()
    calls: list[object] = []
    real_to_thread = asyncio.to_thread

    async def _counting_to_thread(func, /, *args, **kwargs):  # type: ignore[no-untyped-def]
        calls.append(func)
        return await real_to_thread(func, *args, **kwargs)

    monkeypatch.setattr("protocore.runtime.query_engine.asyncio.to_thread", _counting_to_thread)
    expected = engine.snapshot()
    await engine._persist_snapshot()
    assert len(calls) == 1
    stream = engine.events.stream_for(engine.config.tenant_id, engine.config.run_id)
    emitted = [e for e in stream if e.name == "state_snapshot"]
    assert emitted[-1].payload["snapshot"] == expected
