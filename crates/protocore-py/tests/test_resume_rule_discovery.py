# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A turn discovers the run's rule files from the host's sources, once.

``engine.rule_files`` (else ``engine.list_rule_files()``, sync or async) and
``engine.rule_project_roots`` are what ``_populate_discovered_rules`` reads;
an engine that already holds discovered rules asks nothing.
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


def _engine() -> QueryEngine:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hello")
    llm.queue_response(text="again")
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=65_536, rules_discovery_enabled=True),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _run(engine: QueryEngine) -> None:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    async for _ in engine.run(message):
        pass


@pytest.mark.asyncio
async def test_the_rule_files_the_host_lists_are_discovered() -> None:
    engine = _engine()
    engine.rule_files = [("docs/AGENTS.md", "be brief")]  # type: ignore[attr-defined]
    await _run(engine)
    assert [rule.path for rule in engine.discovered_rules] == ["docs/AGENTS.md"]
    assert engine.discovered_rules[0].origin == "workspace"


@pytest.mark.asyncio
async def test_an_async_lister_is_awaited_and_asked_once() -> None:
    engine = _engine()
    asked: list[int] = []

    async def lister() -> list[tuple[str, str]]:
        asked.append(1)
        return [("AGENTS.md", "root rules")]

    engine.list_rule_files = lister  # type: ignore[attr-defined]
    await _run(engine)
    engine.rearm()
    await _run(engine)
    assert asked == [1]
    assert [rule.path for rule in engine.discovered_rules] == ["AGENTS.md"]
