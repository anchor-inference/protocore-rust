# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The run's continuity records (``active_rule_paths``, ``discovered_rules``,
``session_grants``, ``profile_audit``, ``usage_rows``, ``lanes``, ``spans``):
live lists over the crate engine's state, on the wheel."""
from __future__ import annotations

import pytest

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.lanes import Lane
from protocore.runtime.loop_state import LoopState
from protocore.runtime.permission_widen import CommandGrant
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.rules_activation import RuleFile
from protocore.runtime.telemetry import Span
from protocore.runtime.usage_ledger import UsageRow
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


_ITEMS = {
    "active_rule_paths": "docs/AGENTS.md",
    "discovered_rules": RuleFile(path="docs/AGENTS.md", body="be brief", origin="project_mount"),
    "session_grants": CommandGrant("program", "git"),
    "profile_audit": {"actor": "user", "profile": "careful"},
    "usage_rows": UsageRow(
        seq=1, kind="inference", run_id="r", operation_id=None,
        input_tokens=3, output_tokens=4, success=True,
    ),
    "lanes": Lane(lane_id="main", cursor=0, model="m", toolset=("Read",)),
    "spans": Span(name="tool", attributes={"tool": "Read", "recovery": True}),
}


@pytest.mark.parametrize("name", sorted(_ITEMS))
def test_a_continuity_list_is_the_engines_and_outlives_a_rearm(name: str) -> None:
    engine = _engine()
    held = getattr(engine, name)
    assert held == []
    held.append(_ITEMS[name])
    assert getattr(engine, name) == [_ITEMS[name]]
    setattr(engine, name, [_ITEMS[name], _ITEMS[name]])
    assert len(held) == 2
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    assert getattr(engine, name) is held
    assert held == [_ITEMS[name], _ITEMS[name]]


@pytest.mark.parametrize("name", sorted(_ITEMS))
def test_an_item_the_state_cannot_hold_is_held_and_the_snapshot_refused(name: str) -> None:
    # The pin's list takes any item; the state's cannot, so the list is held
    # as the host made it, and the snapshot, which would drop it, refuses.
    engine = _engine()
    item = object()
    getattr(engine, name).append(item)
    assert getattr(engine, name)[-1] is item
    with pytest.raises(rs.UnbuiltError, match=name):
        engine.snapshot()
    delattr(engine, name)
    assert getattr(engine, name) == []
    assert isinstance(engine.snapshot(), dict)


def test_an_engine_init_did_not_build_keeps_the_list_as_its_own() -> None:
    engine = QueryEngine.__new__(QueryEngine)
    engine.profile_audit = []
    engine.profile_audit.append({"actor": "user"})
    assert engine.profile_audit[0]["actor"] == "user"
