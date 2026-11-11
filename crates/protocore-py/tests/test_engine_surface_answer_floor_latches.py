# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The prose gate's latches have one store: the native engine's state.

``AnswerFloorPolicy`` reads and spends ``finalize_prose_gate_used`` and the
pointer repair counters on the native engine; the snapshot writes them and a
resume restores them there. The engine's attributes of the same names, and
``_plain_stop_answer_floor_applies``, read and write that state, so what one
path did is what every other path sees.
"""
from __future__ import annotations

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import (
    Message,
    MessageRole,
    TextBlock,
    ToolResultBlock,
    ToolUseBlock,
)
from protocore.runtime.query import _plain_stop_answer_floor_applies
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


def _seed_unanswered_run(engine: QueryEngine) -> None:
    # Narrated, worked, never came back: everything says "fire" but the latch.
    engine.history.extend(
        [
            Message(role=MessageRole.user, content_blocks=[TextBlock(text="review the service")]),
            Message(
                role=MessageRole.assistant,
                content_blocks=[TextBlock(text="I will delegate the review now.")],
            ),
            Message(
                role=MessageRole.assistant,
                content_blocks=[ToolUseBlock(tool_call_id="t-work", name="Agent", arguments_json="{}")],
            ),
            Message(
                role=MessageRole.tool,
                content_blocks=[
                    ToolResultBlock(tool_call_id="t-work", content="wrote 5 files", is_error=False)
                ],
            ),
        ]
    )


def test_the_latches_are_slots_over_the_native_state() -> None:
    engine = _engine()
    assert engine._finalize_prose_gate_used is False
    assert engine._pointer_answer_repair_attempts == 0
    assert engine._pointer_answer_repair_released is False
    engine._finalize_prose_gate_used = True
    engine._pointer_answer_repair_attempts = 2
    engine._pointer_answer_repair_released = True
    for name in (
        "_finalize_prose_gate_used",
        "_pointer_answer_repair_attempts",
        "_pointer_answer_repair_released",
    ):
        assert name not in engine.__dict__
    # The snapshot carries what was written instead of refusing a host value.
    snapshot = engine.snapshot()
    assert snapshot["finalize_prose_gate_used"] is True
    assert snapshot["pointer_answer_repair_attempts"] == 2
    assert snapshot["pointer_answer_repair_released"] is True


async def test_a_resume_restores_the_latches_the_attributes_read() -> None:
    original = _engine()
    original._finalize_prose_gate_used = True
    original._pointer_answer_repair_attempts = 2
    original._pointer_answer_repair_released = True
    resumed = _engine()
    await resumed.resume_from_snapshot(original.snapshot())
    assert resumed._finalize_prose_gate_used is True
    assert resumed._pointer_answer_repair_attempts == 2
    assert resumed._pointer_answer_repair_released is True


def test_the_predicate_reads_the_latch_the_attribute_writes() -> None:
    engine = _engine()
    _seed_unanswered_run(engine)
    assert _plain_stop_answer_floor_applies(engine) is True
    engine._finalize_prose_gate_used = True
    assert _plain_stop_answer_floor_applies(engine) is False
    engine._finalize_prose_gate_used = False
    assert _plain_stop_answer_floor_applies(engine) is True


async def test_the_predicate_reads_a_latch_the_native_engine_set() -> None:
    # Spent natively (here by a resume, as by the turn's repair): the
    # predicate must see it, not a default kept somewhere else.
    source = _engine()
    source._finalize_prose_gate_used = True
    engine = _engine()
    await engine.resume_from_snapshot(source.snapshot())
    _seed_unanswered_run(engine)
    assert _plain_stop_answer_floor_applies(engine) is False
