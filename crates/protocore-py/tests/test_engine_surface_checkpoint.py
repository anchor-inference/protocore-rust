# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``engine.compact_checkpoint`` is one object the engine and the host share,
as the pin's attribute is: a field changed on it is what the snapshot and the
next request read, and a checkpoint the engine no longer holds keeps what it
had, on the wheel."""
from __future__ import annotations

import asyncio

import pytest

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.compact_checkpoint import CompactCheckpoint
from protocore.runtime.loop_state import LoopState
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


def _saved(engine: QueryEngine):
    return engine.snapshot()["compact_checkpoint"]


def _rearm(engine: QueryEngine) -> None:
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()


def test_a_field_changed_on_the_assigned_checkpoint_is_the_engines() -> None:
    engine = _engine()
    checkpoint = CompactCheckpoint("c", "old", 1)
    engine.compact_checkpoint = checkpoint
    checkpoint.summary = "new"
    checkpoint.retained_from_index = 2
    checkpoint.file_op_facts.append("Write a.py")
    saved = _saved(engine)
    assert (saved["summary"], saved["retained_from_index"], saved["file_op_facts"]) == (
        "new",
        2,
        ["Write a.py"],
    )
    assert engine.compact_checkpoint is checkpoint
    assert checkpoint.file_op_facts is checkpoint.file_op_facts
    assert checkpoint.file_op_facts == ["Write a.py"]


def test_the_checkpoint_read_off_the_engine_is_the_engines_across_a_rearm() -> None:
    engine = _engine()
    engine.compact_checkpoint = CompactCheckpoint("c", "old", 1, ["Read b.py"])
    read = engine.compact_checkpoint
    _rearm(engine)
    read.summary = "after the rearm"
    del read.file_op_facts[0]
    assert engine.compact_checkpoint is read
    saved = _saved(engine)
    assert (saved["summary"], saved["file_op_facts"]) == ("after the rearm", [])


def test_a_replaced_checkpoint_is_the_engines_no_more() -> None:
    engine = _engine()
    old = CompactCheckpoint("c", "old", 1)
    engine.compact_checkpoint = old
    engine.compact_checkpoint = CompactCheckpoint("d", "current", 0)
    old.summary = "stale"
    assert _saved(engine)["summary"] == "current"
    assert old.summary == "stale"
    engine.compact_checkpoint = None
    assert _saved(engine) is None


def test_a_checkpoint_two_engines_hold_is_one_checkpoint() -> None:
    first, second = _engine(), _engine()
    checkpoint = CompactCheckpoint("c", "old", 1)
    first.compact_checkpoint = checkpoint
    second.compact_checkpoint = checkpoint
    checkpoint.summary = "shared"
    assert _saved(first)["summary"] == _saved(second)["summary"] == "shared"


def test_a_value_the_engines_checkpoint_cannot_hold_is_refused_loudly() -> None:
    engine = _engine()
    checkpoint = CompactCheckpoint("c", "old", 1)
    engine.compact_checkpoint = checkpoint
    with pytest.raises(rs.UnbuiltError, match="retained_from_index"):
        checkpoint.retained_from_index = "two"
    with pytest.raises(rs.UnbuiltError, match="file_op_facts"):
        checkpoint.file_op_facts.append(3)
    assert checkpoint.retained_from_index == 1
    assert _saved(engine)["file_op_facts"] == []


def test_a_checkpoint_the_history_replacement_drops_keeps_what_it_had() -> None:
    engine = _engine()
    checkpoint = CompactCheckpoint("c", "old", 1, ["Read b.py"])
    engine.compact_checkpoint = checkpoint

    async def replace() -> None:
        await engine.replace_history([], reason="cleared")

    asyncio.run(replace())
    assert engine.compact_checkpoint is None
    checkpoint.summary = "kept"
    assert (checkpoint.summary, checkpoint.file_op_facts) == ("kept", ["Read b.py"])
    assert _saved(engine) is None


def test_a_resume_restores_a_new_checkpoint_and_lets_the_old_one_go() -> None:
    source = _engine()
    source.compact_checkpoint = CompactCheckpoint("c", "restored", 0)
    snapshot = source.snapshot()
    engine = _engine()
    old = CompactCheckpoint("o", "before", 0)
    engine.compact_checkpoint = old

    async def resume() -> None:
        await engine.resume_from_snapshot(snapshot)

    asyncio.run(resume())
    restored = engine.compact_checkpoint
    assert restored is not old
    assert restored.summary == "restored"
    old.summary = "stale"
    restored.summary = "edited"
    assert _saved(engine)["summary"] == "edited"
    assert old.summary == "stale"
