# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the engine's continuity lists hand out, read twice and across a turn.

On the pin each list attribute is a list of objects: an item read twice is
the same object, and a list the turn assigns afresh
(``engine.usage_rows = append_usage(...)``, ``engine._steer_queue = [...]``)
leaves a host that kept the old list with the old list - its items as they
were, the engine's new list beside it.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime import live_control
from protocore.runtime.permission_widen import CommandGrant
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.rules_activation import RuleFile
from protocore.runtime.usage_ledger import UsageRow
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(ledger: bool = False) -> QueryEngine:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hello")
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(
                model_context_window=65_536, usage_ledger_enabled=ledger, steer_follow_up_enabled=True
            ),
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


def test_a_frozen_record_read_twice_is_one_object() -> None:
    engine = _engine()
    rule = RuleFile(path="docs/AGENTS.md", body="be brief", origin="project_mount")
    grant = CommandGrant("program", "git")
    engine.discovered_rules = [rule]
    engine.session_grants = [grant]
    engine.active_rule_paths = ["docs/AGENTS.md"]
    assert engine.discovered_rules[0] is rule
    assert engine.discovered_rules[0] is engine.discovered_rules[0]
    assert engine.session_grants[0] is grant
    assert engine.session_grants[0] is engine.session_grants[0]
    assert engine.active_rule_paths[0] is engine.active_rule_paths[0]
    assert list(engine.discovered_rules)[0] is rule


def test_a_frozen_record_appended_is_the_object_read_back() -> None:
    engine = _engine()
    rule = RuleFile(path="a.md", body="b", origin="project_mount")
    engine.discovered_rules.append(rule)
    assert engine.discovered_rules[-1] is rule


@pytest.mark.asyncio
async def test_the_usage_rows_a_host_kept_are_the_old_list_after_a_turn() -> None:
    engine = _engine(ledger=True)
    first = UsageRow(seq=1, kind="inference", run_id="run-0", operation_id=None,
                     input_tokens=1, output_tokens=1, success=True)
    engine.usage_rows = [first]
    kept = engine.usage_rows
    await _run(engine)
    # `engine.usage_rows = append_usage(...)`: a new list; the old one is not
    # the engine's any more and still holds what it held.
    assert len(kept) == 1
    assert kept[0] is first
    now = engine.usage_rows
    assert now is not kept
    assert [row.seq for row in now] == [1, 2]
    assert now[0] is first


@pytest.mark.asyncio
async def test_a_queue_a_host_kept_is_the_old_list_after_queue_input() -> None:
    engine = _engine()
    kept = engine._steer_queue
    assert list(kept) == []
    live_control.queue_input(engine, "steer", "one more thing")
    assert list(kept) == []
    now = engine._steer_queue
    assert now is not kept
    assert len(now) == 1
