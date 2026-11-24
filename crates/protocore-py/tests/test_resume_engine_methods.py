# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The resume area's methods and attributes of the native engine: found by the
ordinary lookup before the pin-member fallback, the live queues kept in the
crate's state and written into the snapshot."""

from __future__ import annotations

import asyncio
import inspect

import pytest

import protocore._rs as rs

from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.live_control import QueueMerge, QueueSync, QueuedPrompt
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.rules_activation import RuleFile, discover_agents_md
from protocore.runtime.skill_index import render_skills_catalog
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

METHODS = ("snapshot", "queued", "queue_input", "withdraw_queued", "promote_queued", "load_queued",
           "merge_queued")


def _engine(**rc) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 tool_rules_mark_key="k", rc=LoopConstants(**rc)),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


@pytest.mark.parametrize("name", METHODS)
def test_each_method_is_a_member_of_the_class_not_the_fallback(name: str) -> None:
    attr = inspect.getattr_static(QueryEngine, name)
    assert type(attr).__name__ == "method_descriptor", (name, attr)
    assert callable(getattr(_engine(), name))


def test_the_queue_is_the_engines_state_and_reaches_the_snapshot() -> None:
    engine = _engine(steer_follow_up_enabled=True)
    item = engine.queue_input("steer", "look left", item_id="s1")
    assert isinstance(item, QueuedPrompt) and item.id == "s1"
    assert engine._steer_queue == [item.to_dict()]
    assert engine.queued() == [item]
    snap = engine.snapshot()
    assert snap["steer_queue"] == [item.to_dict()]
    assert snap["follow_up_queue"] == []
    assert engine.withdraw_queued("s1") is True
    assert engine._steer_queue == []
    assert isinstance(engine._queue_sync, QueueSync)
    assert engine._queue_sync.withdrawn == ["s1"]
    merged = engine.merge_queued([], [])
    assert isinstance(merged, QueueMerge) and merged.consumed == []


def test_an_entry_the_native_queue_cannot_hold_is_refused_loudly() -> None:
    # The pin's attribute takes any list; the native queue cannot hold this
    # entry, and says so as a gap of the translation rather than a TypeError
    # the reference never raises.
    # It is held as it is, and the engine is not used while it is.
    engine = _engine()
    entry = [object()]
    engine._steer_queue = entry
    assert engine._steer_queue is entry
    with pytest.raises(rs.UnbuiltError, match="_steer_queue"):
        engine.snapshot()
    # The pin's `del` removes the attribute; assigning it again restores it.
    del engine._steer_queue
    with pytest.raises(AttributeError):
        engine._steer_queue
    engine._steer_queue = []
    assert engine._steer_queue == []
    assert isinstance(engine.snapshot(), dict)


def test_the_caps_refuse_as_the_reference_does() -> None:
    engine = _engine()
    with pytest.raises(ValueError, match="steer_follow_up_disabled"):
        engine.queue_input("steer", "x")


def test_rule_files_and_the_catalogue() -> None:
    rc = LoopConstants(rules_discovery_enabled=True, rules_max_body_bytes=3)
    (rule,) = discover_agents_md([("src/AGENTS.md", "привет")], rc)
    assert rule == RuleFile(path="src/AGENTS.md", body="при", origin="workspace")
    assert rule.to_dict() == {"path": "src/AGENTS.md", "body": "при", "origin": "workspace"}
    with pytest.raises(AttributeError):
        rule.path = "x"  # type: ignore[misc]

    class Entry:
        def __init__(self, name: str, description: str) -> None:
            self.name, self.description = name, description

    async def count(text: str) -> int:
        await asyncio.sleep(0)
        return len(text)

    entries = [Entry("b", "second"), Entry("a", "first")]
    full = asyncio.run(render_skills_catalog(entries, token_counter=count, budget_tokens=10_000))
    assert full.index('Skill(skill="a") — first') < full.index('Skill(skill="b") — second')
    degraded = asyncio.run(render_skills_catalog(entries, token_counter=count, budget_tokens=1))
    assert "first" not in degraded and 'Skill(skill="a")' in degraded
