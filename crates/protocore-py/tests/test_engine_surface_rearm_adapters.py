# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The engine's re-arm, its private counters, the in-memory adapters it
calls, and a tree allowance the host drops, on the wheel."""
from __future__ import annotations

import pytest

import protocore._rs as rs
import protocore._rs._testing as twins
import protocore.tests_support.adapters as pin
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.loop_state import InvalidStateTransitionError, LoopState
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(adapters=pin) -> tuple[QueryEngine, InMemoryLLMProvider, InMemoryHookManager]:
    llm = adapters.InMemoryLLMProvider()
    hooks = adapters.InMemoryHookManager()
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="k",
            rc=LoopConstants(),
        ),
        llm_provider=llm,
        tool_registry=adapters.InMemoryToolRegistry(),
        event_stream=adapters.InMemoryEventStream(),
        hook_manager=hooks,
        skill_store=adapters.InMemorySkillStore(),
        blob_store=adapters.InMemoryBlobStore(),
    )
    return engine, llm, hooks


def _user(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


async def _turn(engine: QueryEngine, llm: InMemoryLLMProvider, text: str = "hi") -> list:
    llm.queue_response(text="answer")
    return [event async for event in engine.run(_user(text))]


async def test_the_hook_list_holds_each_invocation_when_it_is_made() -> None:
    engine, llm, hooks = _engine()
    taken = hooks.invocations
    await _turn(engine, llm)
    # The list taken before the turn, never read again through the attribute.
    assert len(taken) > 0
    assert taken is hooks.invocations
    assert all(len(record) == 3 and record[2] == "t" for record in taken)


async def test_a_list_put_on_the_manager_is_the_one_invocations_go_to() -> None:
    engine, llm, hooks = _engine()
    mine: list = []
    hooks.invocations = mine
    await _turn(engine, llm)
    assert mine and hooks.invocations is mine


@pytest.mark.parametrize(
    ("cls", "name"),
    [
        (twins.InMemoryBlobStore, "get"),
        (twins.InMemoryEventStream, "emit"),
        (twins.InMemoryLLMProvider, "stream_with_tools"),
    ],
)
async def test_a_method_replaced_on_a_native_twin_class_refuses_the_turn(
    monkeypatch: pytest.MonkeyPatch, cls: type, name: str
) -> None:
    # The extension's native twins are the engine's native ports: a method
    # replaced on their class is one the native port would not call.
    engine, llm, _ = _engine(twins)
    original = cls.__dict__[name]
    monkeypatch.setattr(cls, name, lambda self, *a, **k: original(self, *a, **k))
    with pytest.raises(rs.UnbuiltError, match=f"{cls.__name__}.{name} replaced on the class"):
        await _turn(engine, llm)


async def test_a_method_replaced_on_a_pin_adapter_class_is_the_one_the_turn_calls(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # protocore.tests_support is the pin's Python: as on the pin, the turn
    # calls what the class holds when it calls it.
    engine, llm, _ = _engine()
    emitted: list[str] = []
    original_emit = InMemoryEventStream.emit
    original_stream = InMemoryLLMProvider.stream_with_tools

    async def emit(self, event):  # type: ignore[no-untyped-def]
        emitted.append(event.name)
        await original_emit(self, event)

    def stream_with_tools(self, request):  # type: ignore[no-untyped-def]
        emitted.append("stream")
        return original_stream(self, request)

    monkeypatch.setattr(InMemoryEventStream, "emit", emit)
    monkeypatch.setattr(InMemoryLLMProvider, "stream_with_tools", stream_with_tools)
    await _turn(engine, llm)
    assert emitted.count("stream") == 1
    assert len(emitted) > 1


async def test_the_engine_class_own_snapshot_writer_is_not_a_host_override() -> None:
    engine, llm, _ = _engine()
    await _turn(engine, llm)
    snapshots = [
        e for e in engine.events.stream_for("t", "r") if e.name == "state_snapshot"
    ]
    assert snapshots
    written = dict(snapshots[-1].payload["snapshot"])
    now = engine.snapshot()
    # The run clock moved between the two.
    written.pop("run_deadline_elapsed_seconds")
    now.pop("run_deadline_elapsed_seconds")
    assert written == now


async def test_a_ledger_the_host_drops_is_minted_again() -> None:
    engine, llm, _ = _engine()
    await _turn(engine, llm)
    first = engine.run_state.run_work_ledger
    assert first is not None
    engine.run_state.run_work_ledger = None
    engine.snapshot()
    again = engine.run_state.run_work_ledger
    assert again is not None and again is not first


async def test_rearm_refuses_a_live_engine_and_starts_a_settled_one_over() -> None:
    engine, llm, _ = _engine()
    with pytest.raises(InvalidStateTransitionError):
        engine.rearm()
    await _turn(engine, llm)
    assert engine.is_terminal
    engine.skip_terminal_hooks = True
    engine._consecutive_empty_responses = 2
    engine._compaction_attempted_for_current_turn = True
    engine._proactive_suspension_gates_left = 3
    engine._empty_completion_redrive_count = 1
    history = list(engine.history)
    engine.rearm()
    assert engine.state is LoopState.PENDING
    assert engine.turn_count == 0
    assert list(engine.history) == history
    assert engine.skip_terminal_hooks is False
    assert engine._consecutive_empty_responses == 0
    assert engine._compaction_attempted_for_current_turn is False
    assert engine._proactive_suspension_gates_left == 0
    assert engine._empty_completion_redrive_count == 0
    await _turn(engine, llm, "again")
    assert engine.is_terminal


async def test_a_counter_holds_only_its_type() -> None:
    engine, llm, _ = _engine()
    await _turn(engine, llm)
    value = object()
    engine._consecutive_empty_responses = value
    assert engine._consecutive_empty_responses is value
    with pytest.raises(rs.UnbuiltError, match="_consecutive_empty_responses"):
        await _turn(engine, llm)
    # A re-arm starts the counter over, as the pin's does.
    engine.rearm()
    assert engine._consecutive_empty_responses == 0


async def test_replace_history_refuses_a_blank_reason_and_rewrites_the_history() -> None:
    engine, llm, _ = _engine()
    await _turn(engine, llm)
    with pytest.raises(ValueError, match="needs a reason"):
        await engine.replace_history([], reason="  ")
    kept = _user("kept")
    event = await engine.replace_history([kept], reason="reverted")
    assert event.payload["reason"] == "reverted"
    assert engine.history[0] is kept and len(engine.history) == 1


async def test_the_prompt_anchor_follows_what_was_dispatched() -> None:
    engine, _, _ = _engine()
    engine.history.append(_user("hello"))
    engine.note_dispatched_history()
    engine.note_observed_prompt(engine.effective_model_name, 1234)
    assert engine.effective_model_name == "m"
    assert isinstance(engine.request_overhead_tokens(), int)


async def test_total_usage_is_the_engines_own_counters() -> None:
    engine, llm, _ = _engine()
    usage = engine.total_usage
    assert usage is engine.total_usage
    usage.add(input_tokens=100, output_tokens=20)
    # No read of the attribute in between: the snapshot reads the engine.
    assert engine.snapshot()["usage"]["input_tokens"] == 100
    await _turn(engine, llm)
    assert usage.input_tokens == engine.snapshot()["usage"]["input_tokens"] >= 100


async def test_an_assigned_usage_becomes_the_engines_and_the_old_one_keeps_its_counts() -> None:
    from protocore.runtime.usage import TokenUsage

    engine, llm, _ = _engine()
    old = engine.total_usage
    old.add(input_tokens=5)
    mine = TokenUsage(input_tokens=42, output_tokens=7)
    engine.total_usage = mine
    assert engine.total_usage is mine
    assert engine.snapshot()["usage"]["input_tokens"] == 42
    mine.add(input_tokens=1)
    assert engine.snapshot()["usage"]["input_tokens"] == 43
    assert old.input_tokens == 5
    await _turn(engine, llm)
    engine.rearm()
    # A re-arm starts the counters over; the object handed out keeps its own.
    kept = mine.input_tokens
    assert kept >= 43
    assert engine.total_usage is not mine
    assert engine.total_usage.input_tokens == 0
    assert mine.input_tokens == kept


async def test_an_engine_counter_holds_only_integers() -> None:
    engine, _, _ = _engine()
    with pytest.raises(rs.UnbuiltError, match="input_tokens"):
        engine.total_usage.input_tokens = "many"


async def test_the_verification_lifecycle_is_the_engines() -> None:
    engine, _, _ = _engine()
    assert engine.verification_lifecycle.state.value == "not_requested"
    with pytest.raises(ValueError, match="must not be empty or padded"):
        engine.begin_evidence_collection(ledger_id=" x")
    engine.begin_evidence_collection(ledger_id="ledger-1")
    lifecycle = engine.verification_lifecycle
    assert lifecycle.state.value == "executing"
    assert lifecycle.ledger.ledger_id == "ledger-1"
    assert engine.snapshot()["verification"]["state"] == "executing"
    with pytest.raises(ValueError, match="new execution attempt"):
        engine.begin_evidence_collection(ledger_id="ledger-2")


async def test_rearm_hands_the_run_the_hosts_recovery_budget_itself() -> None:
    from protocore.contracts.recovery import RecoveryBudget

    engine, llm, _ = _engine()
    await _turn(engine, llm)
    budget = RecoveryBudget(max_attempts=3)
    engine.rearm(recovery_budget=budget)
    assert engine.run_state.recovery_budget is budget
    assert engine.recovery_budget is budget
