# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``engine.compaction_state`` is the engine's own state, read and written in place.

* a counter assigned through it is what a snapshot carries;
* its containers change the state in place (``summarised_turn_ids.add``,
  ``failed_anchor_keys[...] = n``, ``blob_refs_created.append``);
* a ``CompactionState`` assigned to the engine becomes the engine's: what is
  written through that object afterwards reaches the engine, as it does on
  the pin, where the engine holds the very object;
* a re-arm clears the two retry budgets and keeps the rest;
* an object of another type is held as it is and refuses the engine's use.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.context.compaction import CompactionState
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
from protocore._rs import UnbuiltError


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=4096),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_writes_through_the_attribute_reach_the_snapshot() -> None:
    engine = _engine()
    state = engine.compaction_state
    state.retry_count = 2
    engine.compaction_state.reactive_retry_count = 1
    state.summarised_turn_ids.add("t1")
    state.failed_anchor_keys["a"] = 3
    state.blob_refs_created.append("blob-1")

    carried = engine.snapshot()["compaction"]
    assert carried["retry_count"] == 2
    assert carried["reactive_retry_count"] == 1
    assert carried["summarised_turn_ids"] == ["t1"]
    assert carried["failed_anchor_keys"] == {"a": 3}
    assert carried["blob_refs_created"] == ["blob-1"]

    assert "t1" in engine.compaction_state.summarised_turn_ids
    assert engine.compaction_state.summarised_turn_ids == {"t1"}
    assert dict(engine.compaction_state.failed_anchor_keys) == {"a": 3}
    assert engine.compaction_state.blob_refs_created == ["blob-1"]
    del state.failed_anchor_keys["a"]
    state.summarised_turn_ids.discard("t1")
    assert not engine.compaction_state.summarised_turn_ids
    assert not engine.compaction_state.failed_anchor_keys
    with pytest.raises(KeyError):
        _ = state.failed_anchor_keys["gone"]


def test_an_assigned_state_becomes_the_engines() -> None:
    engine = _engine()
    mine = CompactionState(retry_count=2, summarised_turn_ids={"t1"})
    engine.compaction_state = mine
    assert engine.compaction_state.retry_count == 2
    assert engine.compaction_state == mine
    mine.retry_count = 4
    mine.summarised_turn_ids.add("t2")
    assert engine.compaction_state.retry_count == 4
    assert engine.compaction_state.summarised_turn_ids == {"t1", "t2"}
    assert repr(engine.compaction_state).startswith("CompactionState(retry_count=4")


def test_another_object_is_held_and_refuses_the_engine_loudly() -> None:
    engine = _engine()
    other = object()
    engine.compaction_state = other  # type: ignore[assignment]
    assert engine.compaction_state is other
    with pytest.raises(UnbuiltError):
        engine.snapshot()


def test_a_rearm_clears_only_the_retry_budgets() -> None:
    engine = _engine()
    engine.compaction_state = CompactionState(
        retry_count=2, reactive_retry_count=2, summarised_turn_ids={"kept"}
    )
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    assert engine.compaction_state.retry_count == 0
    assert engine.compaction_state.reactive_retry_count == 0
    assert engine.compaction_state.summarised_turn_ids == {"kept"}


def test_the_checkpoint_is_taken_by_value_and_read_back() -> None:
    from protocore.runtime.compact_checkpoint import CompactCheckpoint

    engine = _engine()
    assert engine.compact_checkpoint is None
    checkpoint = CompactCheckpoint(
        entry_id="ckpt_1",
        summary="compacted",
        retained_from_index=3,
        file_op_facts=["Write:a.md"],
        instructions="keep",
        reason="auto",
    )
    engine.compact_checkpoint = checkpoint
    assert engine.compact_checkpoint == checkpoint
    assert engine.snapshot()["compact_checkpoint"] == checkpoint.to_dict()
    engine.compact_checkpoint = None
    assert engine.compact_checkpoint is None


def test_proactive_memory_reads_off_the_engine() -> None:
    engine = _engine()
    assert engine._idle_compaction_probe is None
    engine._idle_compaction_probe = None
    assert engine._idle_compaction_probe is None


def test_a_read_is_the_same_object_across_a_rearm() -> None:
    from protocore.runtime.compact_checkpoint import CompactCheckpoint

    engine = _engine()
    state = engine.compaction_state
    assert engine.compaction_state is state
    mine = CompactionState(retry_count=1)
    engine.compaction_state = mine
    assert engine.compaction_state is mine
    checkpoint = CompactCheckpoint(entry_id="c", summary="s", retained_from_index=1)
    engine.compact_checkpoint = checkpoint
    assert engine.compact_checkpoint is checkpoint
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    assert engine.compaction_state is mine
    assert engine.compact_checkpoint is checkpoint
