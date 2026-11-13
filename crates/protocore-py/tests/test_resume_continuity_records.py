# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The run's continuity records are live lists over the engine's state.

A change through the attribute reaches the snapshot; the list is the same
object for the engine's life (a re-arm keeps it); an item the native record
cannot hold is refused loudly; a resume brings the records back as records.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.lanes import Lane
from protocore.runtime.loop_state import LoopState
from protocore.runtime.permission_widen import CommandGrant
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.rules_activation import RuleFile
from protocore.runtime.telemetry import Span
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
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=4096),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_changes_through_the_lists_reach_the_snapshot() -> None:
    engine = _engine()
    engine.active_rule_paths.append("docs/AGENTS.md")
    engine.discovered_rules = [RuleFile(path="docs/AGENTS.md", body="b", origin="workspace")]
    engine.session_grants.append(CommandGrant("program", "git"))
    engine.profile_audit.append({"actor": "user"})
    engine.spans.append(Span(name="tool", attributes={"recovery": True}))
    engine.lanes.append(Lane(lane_id="main", cursor=0, model="m", toolset=("Read",)))
    snap = engine.snapshot()
    assert snap["active_rule_paths"] == ["docs/AGENTS.md"]
    assert snap["discovered_rules"] == [{"path": "docs/AGENTS.md", "body": "b", "origin": "workspace"}]
    assert snap["session_grants"] == [{"kind": "program", "value": "git"}]
    assert snap["profile_audit"] == [{"actor": "user"}]
    assert snap["spans"] == [{"name": "tool", "attributes": {"recovery": True}}]
    assert snap["lanes"][0]["toolset"] == ["Read"]
    assert engine.session_grants == [CommandGrant("program", "git")]
    del engine.session_grants[0]
    assert engine.snapshot()["session_grants"] == []


def test_a_list_is_one_object_across_a_rearm() -> None:
    engine = _engine()
    before = engine.spans
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    assert engine.spans is before


def test_an_item_no_record_can_hold_is_refused() -> None:
    engine = _engine()
    with pytest.raises(UnbuiltError):
        engine.lanes.append("main")
    assert engine.snapshot()["lanes"] == []


@pytest.mark.asyncio
async def test_a_resume_brings_the_records_back() -> None:
    source = _engine()
    source.session_grants = [CommandGrant("program", "git")]
    source.spans = [Span(name="tool", attributes={"tool": "Read"})]
    resumed = _engine()
    await resumed.resume_from_snapshot(source.snapshot())
    assert resumed.session_grants == [CommandGrant("program", "git")]
    assert isinstance(resumed.session_grants[0], CommandGrant)
    assert resumed.spans == source.spans


def test_an_engine_init_did_not_build_takes_plain_attributes() -> None:
    engine = QueryEngine.__new__(QueryEngine)
    engine.profile_audit = []
    engine.profile_audit.append({"actor": "user"})
    assert engine.profile_audit[0]["actor"] == "user"
