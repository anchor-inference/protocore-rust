# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The compaction gates a host puts on the engine are the ones the turn asks.

The pin's turn calls ``engine.needs_emergency_compaction()`` and
``engine.needs_compaction()`` at turn start (``query.py:2530-2533``); a
replacement on the instance answers instead of the engine's estimate.
``None`` put there is refused: the pin's turn would raise ``TypeError``
calling it.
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
from protocore._rs import UnbuiltError


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=65_536),
        ),
        llm_provider=InMemoryLLMProvider(),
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
async def test_the_turn_asks_the_hosts_gates() -> None:
    engine = _engine()
    asked: list[str] = []

    def emergency() -> bool:
        asked.append("emergency")
        return False

    def routine() -> bool:
        asked.append("routine")
        return False

    engine.needs_emergency_compaction = emergency  # type: ignore[method-assign]
    engine.needs_compaction = routine  # type: ignore[method-assign]
    await _run(engine)
    assert asked[:2] == ["emergency", "routine"]


def test_none_in_place_of_a_gate_is_refused() -> None:
    engine = _engine()
    with pytest.raises(UnbuiltError):
        engine.needs_compaction = None  # type: ignore[assignment]
