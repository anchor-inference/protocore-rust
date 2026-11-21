# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The members of the pin's ``QueryEngine`` a host or a turn policy calls besides the turn.

Each answers as the pin's (``protocore/runtime/query_engine.py``):
``persist_snapshot`` goes through whatever ``_persist_snapshot`` the object
resolves to, the instance's first, as a host that replaces it expects.
"""
from __future__ import annotations

import inspect
import re
from types import SimpleNamespace

import pytest

from protocore.contracts.evidence import RunTreeOrigin
from protocore.contracts.outcome import RunCause, RunOutcome
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.step_settings import StepSettings
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolResultBlock, ToolUseBlock
from protocore.runtime.events import EventType, TurnEvent
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Events:
    """An event stream that keeps what is emitted."""

    def __init__(self) -> None:
        self.events: list = []

    async def emit(self, event) -> None:
        self.events.append(event)

    async def subscribe(self, *_a, **_k):
        if False:
            yield None

    async def trim(self, *_a, **_k) -> None:
        return None


def _engine(*, ttl: int = 0, pool=None, **config) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=4096, pending_interrupt_ttl_seconds=ttl),
            **config,
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=_Events(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        background_pool=pool,
    )


def _user(text: str = "hi") -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


# --- persist_snapshot ---------------------------------------------------------------------------


def test_persist_snapshot_is_a_coroutine_function_of_the_class() -> None:
    assert inspect.iscoroutinefunction(QueryEngine.persist_snapshot)
    assert QueryEngine.persist_snapshot.__qualname__ == "QueryEngine.persist_snapshot"


async def test_persist_snapshot_writes_the_snapshot_event() -> None:
    engine = _engine()
    await engine.persist_snapshot()
    names = [event.name for event in engine.events.events]
    assert names == ["state_snapshot"]


async def test_persist_snapshot_goes_through_a_replaced_persist_snapshot_on_the_instance() -> None:
    engine = _engine()
    calls: list[str] = []

    async def _persist() -> None:
        calls.append("instance")

    engine._persist_snapshot = _persist
    await engine.persist_snapshot()
    assert calls == ["instance"]
    assert engine.events.events == []


async def test_persist_snapshot_goes_through_a_subclass_override() -> None:
    calls: list[str] = []

    class _Custom(QueryEngine):
        async def _persist_snapshot(self) -> None:
            calls.append("subclass")

    engine = _engine()
    engine.__class__ = _Custom
    await engine.persist_snapshot()
    assert calls == ["subclass"]


# --- the request record -----------------------------------------------------------------------


def test_new_tool_call_id_is_the_providers_shape_and_fresh() -> None:
    engine = _engine()
    first, second = engine.new_tool_call_id(), engine.new_tool_call_id()
    assert re.fullmatch(r"toolu_[0-9a-f]{12}", first)
    assert first != second


def test_last_request_manifest_is_a_property_of_the_class() -> None:
    assert isinstance(inspect.getattr_static(QueryEngine, "last_request_manifest"), property) or hasattr(
        QueryEngine, "last_request_manifest")
    engine = _engine()
    assert engine.last_request_manifest is None
    with pytest.raises(AttributeError):
        engine.last_request_manifest = {}


def test_note_request_manifest_keeps_the_reference_and_hands_out_copies() -> None:
    engine = _engine()
    manifest = SimpleNamespace(manifest_id="man-1", manifest_schema_version=3, attempt_id="att-1")
    engine.note_request_manifest(manifest)
    reference = engine.last_request_manifest
    assert reference == {"manifest_id": "man-1", "manifest_schema_version": 3, "attempt_id": "att-1"}
    reference["manifest_id"] = "edited"
    assert engine.last_request_manifest["manifest_id"] == "man-1"
    assert engine.snapshot()["last_request_manifest"]["manifest_id"] == "man-1"


def test_note_step_settings_is_what_last_step_settings_reads() -> None:
    engine = _engine()
    assert engine.last_step_settings is None
    settings = StepSettings(turn_id="turn-1", model="m", tool_count=2)
    engine.note_step_settings(settings)
    assert engine.last_step_settings == settings


# --- the turn's own steps ---------------------------------------------------------------------


def test_run_outcome_of_a_completed_run() -> None:
    engine = _engine()
    assert engine._run_outcome("end_turn", None) == (RunOutcome.completed, None)


def test_run_outcome_of_a_cancelled_stop_outranks_a_wind_down() -> None:
    engine = _engine()
    outcome, cause = engine._run_outcome("cancelled", "deadline")
    assert outcome is RunOutcome.stopped
    assert cause == RunCause(kind="cancelled")


def test_run_outcome_of_a_failed_engine_without_a_recorded_cause() -> None:
    engine = _engine()
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.FAILED)
    outcome, cause = engine._run_outcome(None, None)
    assert outcome is RunOutcome.failed
    assert cause == RunCause(kind="error")


def test_reset_per_turn_state_zeroes_the_turn_counters() -> None:
    engine = _engine()
    engine._tool_call_truncated_recovery_count = 4
    engine._post_tool_empty_nudge_count = 2
    engine._reset_per_turn_state()
    assert engine._tool_call_truncated_recovery_count == 0
    assert engine._post_tool_empty_nudge_count == 0
    engine._reset_per_turn_state()


def test_history_can_be_continued() -> None:
    engine = _engine()
    with pytest.raises(IndexError):
        engine._history_can_be_continued()
    engine.history.append(_user())
    assert engine._history_can_be_continued() is True
    engine.history.append(Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="done")]))
    assert engine._history_can_be_continued() is False
    engine.history.append(Message(role=MessageRole.assistant, content_blocks=[
        ToolUseBlock(tool_call_id="c1", name="Read", arguments_json="{}")]))
    assert engine._history_can_be_continued() is True
    engine.history.append(Message(role=MessageRole.user, content_blocks=[
        ToolResultBlock(tool_call_id="c1", content="x")]))
    assert engine._history_can_be_continued() is True


def test_interrupt_expiry_ms_follows_the_time_to_live() -> None:
    assert _engine()._interrupt_expiry_ms(1000) is None
    assert _engine(ttl=30)._interrupt_expiry_ms(1000) == 31_000


def test_interrupt_expiry_ms_is_python_arithmetic_past_64_bits() -> None:
    # The pin's `created_at_ms + seconds * 1000` on Python ints: no overflow.
    assert _engine(ttl=30)._interrupt_expiry_ms(2**70) == 2**70 + 30_000
    assert _engine(ttl=2**62)._interrupt_expiry_ms(1) == 1 + 2**62 * 1000
    assert _engine(ttl=30)._interrupt_expiry_ms(1.5) == 30_001.5


def test_project_public_turn_event_passes_an_ungated_event_and_stamps_a_stop() -> None:
    engine = _engine()
    start = TurnEvent(type=EventType.MESSAGE_START, run_id="run-1", payload={})
    assert engine._project_public_turn_event(start) == (start,)
    stop = TurnEvent(type=EventType.MESSAGE_STOP, run_id="run-1", payload={"stop_reason": "end_turn"})
    (stamped,) = engine._project_public_turn_event(stop)
    assert stamped.payload["outcome"] == "completed"


def test_prompt_anchor_without_an_anchor() -> None:
    engine = _engine()
    assert engine._live_prompt_anchor() is None
    assert engine._prompt_anchor_record() is None


def test_prompt_anchor_of_the_live_history() -> None:
    engine = _engine()
    engine.history.append(_user())
    engine.note_dispatched_history()
    engine.note_observed_prompt("m", 1234)
    anchor = engine._live_prompt_anchor()
    assert anchor is not None and anchor.prompt_tokens == 1234
    assert engine._prompt_anchor_record() == {"model": "m", "prompt_tokens": 1234, "prefix_length": 1}
    engine.history.clear()
    engine.history.append(_user("other"))
    assert engine._live_prompt_anchor() is None
    assert engine._prompt_anchor_record() is None


class _Pool:
    def __init__(self, items):
        self.items = items
        self.asked: list[str] = []

    def list(self, session_id):
        self.asked.append(session_id)
        return self.items


def test_live_background_task_ids() -> None:
    assert _engine()._live_background_task_ids() == []
    pool = _Pool([
        SimpleNamespace(id="b", status="running"),
        SimpleNamespace(id="a", status="running"),
        SimpleNamespace(id="c", status="succeeded"),
    ])
    engine = _engine(pool=pool)
    assert engine._live_background_task_ids() == ["a", "b"]
    assert pool.asked == ["s"]


def test_evidence_origin_belongs_to_the_engine() -> None:
    engine = _engine()
    exact = RunTreeOrigin(run_id="run-1", root_run_id="run-1", depth=0)
    child = RunTreeOrigin(run_id="run-2", root_run_id="run-1", depth=1, parent_run_id="run-1", subagent_id="sub-1")
    stranger = RunTreeOrigin(run_id="run-9", root_run_id="run-9", depth=0)
    assert engine._evidence_origin_belongs_to_exact_engine(exact) is True
    assert engine._evidence_origin_belongs_to_exact_engine(child) is False
    assert engine._evidence_origin_belongs_to_engine_tree(child) is True
    assert engine._evidence_origin_belongs_to_engine_tree(stranger) is False


async def test_restore_provider_chain_position_without_a_chain() -> None:
    engine = _engine()
    assert inspect.iscoroutinefunction(QueryEngine._restore_provider_chain_position)
    await engine._restore_provider_chain_position({"model_name": "m2", "provider_chain_advances": 0})
    assert engine.config.model_name == "m2"


async def test_restore_provider_chain_position_refuses_a_walk_without_a_chain() -> None:
    engine = _engine()
    with pytest.raises(ValueError, match="no provider chain"):
        await engine._restore_provider_chain_position({"model_name": "m", "provider_chain_advances": 2})
