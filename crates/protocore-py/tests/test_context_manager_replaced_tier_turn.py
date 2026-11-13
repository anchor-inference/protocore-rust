# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A tier of the manager's module replaced while a turn opens stops it loudly.

The pin's turn reaches ``protocore.runtime.context.manager.run_floor`` (and the
other tiers) through the engine's manager at every pass; a turn that ran the
crate's own tier instead would compact where the host took the tier away.
"""
from __future__ import annotations

import pytest

import protocore.runtime.context.manager as manager_module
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


@pytest.mark.asyncio
async def test_a_replaced_floor_stops_the_turn_loudly(monkeypatch: pytest.MonkeyPatch) -> None:
    engine = _engine()

    async def _raises(*_: object, **__: object) -> None:
        raise RuntimeError("floor unavailable")

    monkeypatch.setattr(manager_module, "run_floor", _raises)
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    with pytest.raises(UnbuiltError, match="run_floor"):
        [event async for event in engine.run(message)]
