# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Private names of ``protocore.runtime.query`` about how a turn ends,
called by the host on the native engine the way the pin's tests call them.
"""
from __future__ import annotations

from typing import Any

import pytest

from protocore.contracts.types import (
    COMPACTION_SUMMARY_METADATA_KEY,
    SESSION_HISTORY_SEED_METADATA_KEY,
    SYNTHETIC_RECOVERY_METADATA_KEY,
    SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    Message,
    MessageRole,
    TextBlock,
    ToolResultBlock,
    ToolUseBlock,
)


def _engine(**rc: Any) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
            tool_rules_mark_key="k", rc=LoopConstants(**rc),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _user(text: str, **metadata: Any) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)], metadata=metadata)


def _assistant(block: Any) -> Message:
    return Message(role=MessageRole.assistant, content_blocks=[block])


# --- _run_produced_output ------------------------------------------------------------


def test_produced_output_reads_this_rounds_messages_of_the_native_engine() -> None:
    from protocore.runtime.query import _run_produced_output

    engine = _engine()
    seeded = {SESSION_HISTORY_SEED_METADATA_KEY: True}
    engine.history = [
        _user("old task", **seeded),
        Message(
            role=MessageRole.assistant,
            content_blocks=[TextBlock(text="old answer")],
            metadata=seeded,
        ),
        _user("new task"),
    ]
    assert _run_produced_output(engine) is False
    engine.history = [*engine.history, _assistant(TextBlock(text="  "))]
    assert _run_produced_output(engine) is False
    engine.history = [
        *engine.history,
        _assistant(ToolUseBlock(tool_call_id="c", name="Read", arguments_json="{}")),
        Message(
            role=MessageRole.tool,
            content_blocks=[ToolResultBlock(tool_call_id="c", content="x", is_error=False)],
        ),
        _user("wrap up", **{SYNTHETIC_RECOVERY_METADATA_KEY: SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR}),
    ]
    assert _run_produced_output(engine) is True


def test_a_compaction_summary_of_the_round_is_output() -> None:
    from protocore.runtime.query import _run_produced_output

    engine = _engine()
    engine.history = [
        _user("task"),
        Message(
            role=MessageRole.user,
            content_blocks=[TextBlock(text="<compacted-turn>work</compacted-turn>")],
            metadata={COMPACTION_SUMMARY_METADATA_KEY: True},
        ),
    ]
    assert _run_produced_output(engine) is True


# --- _maybe_inject_pre_terminal_self_verify ----------------------------------------


class _Config:
    def __init__(self, rc: Any, trigger: Any) -> None:
        self.rc = rc
        self.pre_terminal_self_verify_trigger = trigger
        self.run_id = "run"
        self.tenant_id = "tenant"


class _Engine:
    """An object that is not the native engine: read as the pin reads it."""

    def __init__(self, rc: Any, trigger: Any) -> None:
        self.config = _Config(rc, trigger)
        self.history: list[Any] = []
        self.persisted = 0

    def turn_id(self) -> str:
        return "turn"

    async def _persist_snapshot(self) -> None:
        self.persisted += 1


async def test_self_verify_on_an_object_injects_once_and_persists() -> None:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY
    from protocore.runtime.query import _maybe_inject_pre_terminal_self_verify

    rc = LoopConstants(pre_terminal_self_verify_enabled=True)
    engine = _Engine(rc, lambda _e: "check the ref")
    assert await _maybe_inject_pre_terminal_self_verify(engine) is True
    assert engine._pre_terminal_self_verify_used is True
    assert engine._self_verify_extra_turns_used == 1
    assert engine.persisted == 1
    (message,) = engine.history
    assert message.role is MessageRole.user and message.text == "check the ref"
    assert message.metadata[SYNTHETIC_RECOVERY_METADATA_KEY] == SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY
    assert await _maybe_inject_pre_terminal_self_verify(engine) is False
    assert engine.persisted == 1


async def test_self_verify_declines_and_swallows_an_exception_of_the_trigger() -> None:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query import _maybe_inject_pre_terminal_self_verify

    def boom(_e: Any) -> str:
        raise RuntimeError("trigger blew up")

    on = LoopConstants(pre_terminal_self_verify_enabled=True)
    for rc, trigger in (
        (LoopConstants(), lambda _e: "x"),
        (on, None),
        (on, lambda _e: ""),
        (on, boom),
        (LoopConstants(pre_terminal_self_verify_enabled=True, pre_terminal_self_verify_max_extra_turns=0), lambda _e: "x"),
    ):
        engine = _Engine(rc, trigger)
        assert await _maybe_inject_pre_terminal_self_verify(engine) is False
        assert engine.history == [] and engine.persisted == 0


async def test_self_verify_on_the_native_engine_runs_the_crates_function() -> None:
    from protocore.runtime.query import _maybe_inject_pre_terminal_self_verify

    engine = _engine()
    # Disabled by default: nothing injected.
    assert await _maybe_inject_pre_terminal_self_verify(engine) is False
    assert list(engine.history) == []


# --- the long-file helpers as async generators ---------------------------------------


async def test_the_long_file_helpers_are_async_generators_over_the_native_engine() -> None:
    from protocore.runtime.query import (
        _maybe_drive_longfile_convergence,
        _maybe_seal_longfile_at_voluntary_finish,
    )

    engine = _engine()
    assert [item async for item in _maybe_seal_longfile_at_voluntary_finish(engine)] == []
    # The driver is off: no event, the False sentinel last.
    assert [item async for item in _maybe_drive_longfile_convergence(engine)] == [False]


# --- request assembly ----------------------------------------------------------------


def test_prepend_and_normalize_keep_the_objects_they_do_not_turn() -> None:
    from protocore.runtime.query import (
        _normalize_outbound_system_messages,
        _prepend_system_sections,
    )

    task = _user("task")
    legacy = Message(
        role=MessageRole.system,
        content_blocks=[TextBlock(text="<compacted-turn>s</compacted-turn>")],
        metadata={COMPACTION_SUMMARY_METADATA_KEY: True},
    )
    assert _prepend_system_sections((), (task,)) == [task]
    assert _prepend_system_sections(("", ""), (task,))[0] is task
    assembled = _prepend_system_sections(("A", "", "B"), (task, legacy))
    assert assembled[0].role is MessageRole.system and assembled[0].text == "A\n\nB"
    assert assembled[1] is task
    normalized, converted = _normalize_outbound_system_messages(assembled)
    assert converted == 1
    assert normalized[0] is assembled[0] and normalized[1] is task
    assert normalized[2].role is MessageRole.user
    assert normalized[2].metadata[COMPACTION_SUMMARY_METADATA_KEY] is True
    assert legacy.role is MessageRole.system


async def test_a_legacy_system_summary_goes_out_as_a_user_message() -> None:
    from protocore.tests_support.adapters import InMemoryLLMProvider

    engine = _engine()
    llm = InMemoryLLMProvider()
    llm.queue_response(text="ok")
    engine.llm = llm
    engine.history = [
        _user("earlier"),
        Message(
            role=MessageRole.system,
            content_blocks=[TextBlock(text="<compacted-turn>s</compacted-turn>")],
            metadata={COMPACTION_SUMMARY_METADATA_KEY: True},
        ),
    ]
    events = [event async for event in engine.run(_user("go on"))]
    assert events[-1].payload["outcome"] == "completed"
    (request,) = llm.calls
    assert [i for i, m in enumerate(request.messages) if m.role is MessageRole.system] in ([], [0])


# --- recovery ------------------------------------------------------------------------


def test_the_overflow_retry_cap_applies_only_inside_the_recovery() -> None:
    from protocore.runtime.query import _apply_context_overflow_retry_output_cap

    engine = _engine()
    assert _apply_context_overflow_retry_output_cap(engine, 8_192) == 8_192
    engine._context_overflow_retry_max_tokens = 4_096
    assert _apply_context_overflow_retry_output_cap(engine, 8_192) == 4_096
    assert _apply_context_overflow_retry_output_cap(engine, 1_000) == 1_000


async def test_a_retry_waits_on_the_stop_and_is_refused_once_stopping() -> None:
    import time

    from protocore.runtime.query import (
        _await_transient_retry_backoff,
        _transient_retry_permitted,
    )

    engine = _engine(agent_max_seconds=60.0)
    engine._run_started_monotonic = time.monotonic()
    assert _transient_retry_permitted(engine) is True
    started = time.monotonic()
    await _await_transient_retry_backoff(engine, 0.05)
    assert time.monotonic() - started >= 0.04
    engine.stop()
    assert _transient_retry_permitted(engine) is False
    started = time.monotonic()
    await _await_transient_retry_backoff(engine, 30.0)
    assert time.monotonic() - started < 1.0
    late = _engine(agent_max_seconds=60.0)
    late._run_started_monotonic = time.monotonic() - 3_600.0
    assert _transient_retry_permitted(late) is False


# --- the proactive suspension ---------------------------------------------------------


def test_a_suspension_counts_its_gate_visits_down() -> None:
    from protocore.runtime.query import (
        _proactive_llm_tiers_allowed,
        _suspend_proactive_compaction,
    )

    engine = _engine(compaction_proactive_suspension_iterations=2)
    engine.history = [_user("task " * 50)]
    _suspend_proactive_compaction(engine)
    assert engine.proactive_compaction_suspended is True
    assert [_proactive_llm_tiers_allowed(engine) for _ in range(3)] == [False, False, True]
    assert engine.proactive_compaction_suspended is False


# --- _history_tool_result_is_terminal -------------------------------------------------


def test_a_tool_result_is_terminal_by_its_own_call_and_metadata() -> None:
    from protocore.contracts.types import TERMINAL_TOOL_METADATA_KEY
    from protocore.runtime.query import _history_tool_result_is_terminal

    def call(call_id: str, name: str) -> Message:
        return _assistant(ToolUseBlock(tool_call_id=call_id, name=name, arguments_json="{}"))

    def result(call_id: str, *, terminal: bool, error: bool = False) -> Message:
        metadata = {TERMINAL_TOOL_METADATA_KEY: True} if terminal else {}
        return Message(
            role=MessageRole.tool,
            content_blocks=[
                ToolResultBlock(tool_call_id=call_id, content="x", is_error=error, metadata=metadata)
            ],
        )

    engine = _engine()
    engine.history = [
        _user("task"),
        call("a", "Other"), result("a", terminal=True),
        call("b", "Final"), result("b", terminal=True, error=True),
        call("c", "Final"), result("c", terminal=False),
    ]
    assert _history_tool_result_is_terminal(engine, "a") is True
    assert _history_tool_result_is_terminal(engine, "b") is False
    assert _history_tool_result_is_terminal(engine, "c") is False
    assert _history_tool_result_is_terminal(engine, "missing") is False


# --- a consultation the host makes ----------------------------------------------------


def _finalize_engine(**rc: Any) -> Any:
    from protocore.runtime import forced_terminal

    engine = _engine(terminal_tool_nudge_enabled=True, **rc)
    engine.history = [_user("compare"), _assistant(TextBlock(text="The answer."))]
    forced_terminal.arm(engine)
    return engine


def test_turn_at_builds_the_contexts_dataclass() -> None:
    from protocore.contracts.turn_policy import TurnContext, TurnCoordinate, TurnFlags
    from protocore.runtime.query import _turn_at

    engine = _engine()
    flags = TurnFlags()
    turn = _turn_at(engine, flags, TurnCoordinate.turn_start, turn_budget=7, finish_reason="stop")
    assert isinstance(turn, TurnContext)
    assert turn.engine is engine and turn.flags is flags
    assert turn.turn_budget == 7 and turn.finish_reason == "stop"
    assert turn.coordinate is TurnCoordinate.turn_start


async def test_the_core_policies_lift_the_forcing_for_a_question() -> None:
    from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective, TurnFlags
    from protocore.runtime import forced_terminal
    from protocore.runtime.query import _CORE_TURN_POLICIES, _turn_at

    engine = _finalize_engine()
    engine.history = [*engine.history, _user("And for SQLite?")]
    turn = _turn_at(engine, TurnFlags(), TurnCoordinate.turn_start, turn_budget=10)
    events = [event async for event in _CORE_TURN_POLICIES.apply(turn)]
    assert events == []
    assert turn.outcome.directive is TurnDirective.proceed
    # The engine expects no terminal tool: nothing is owed, the forcing goes.
    assert forced_terminal.is_armed(engine) is False


async def test_a_nudge_policy_of_host_callables_sets_the_outcome_in_place() -> None:
    from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective, TurnFlags
    from protocore.runtime.events import EventType, TurnEvent
    from protocore.runtime.query import _turn_at
    from protocore.runtime.turn_policies.terminal_nudge import (
        ForcedTerminalCall,
        TerminalNudgePolicy,
    )

    calls: list[str] = []

    async def complete(_engine: Any, reason: str) -> Any:
        calls.append(f"complete={reason}")
        yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"reason": reason})

    def charge(_engine: Any) -> int:
        calls.append("charge")
        return 1

    forced = ForcedTerminalCall(
        answer_delivered=lambda _e: True,
        tool_registered=lambda _e: True,
        arm=lambda _e: True,
        armed=lambda _e: True,
        release=lambda _e: calls.append("release"),
        question_pending=lambda _e: False,
        working_again=lambda _e: False,
        work_requested=lambda _e: False,
        write_first_before_sealing=lambda _e: False,
        slot_taken=lambda _e: False,
        charge=charge,
        set_mode=lambda _e, mode: calls.append(f"mode={mode}"),
        exhausted=lambda _e: True,
        complete=complete,
    )
    policy = TerminalNudgePolicy(
        required=lambda _e: True,
        append=lambda _e: None,
        state_change=lambda _e, _r: TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={}),
        forced=forced,
    )
    assert policy.name == "terminal_nudge"
    assert TurnCoordinate.turn_start in policy.coordinates
    engine = _engine()
    turn = _turn_at(engine, TurnFlags(), TurnCoordinate.turn_start, turn_budget=10)
    outcome = turn.outcome
    events = [event async for event in policy.apply(turn)]
    assert [e.payload["reason"] for e in events] == ["terminal_tool_forced_exhausted"]
    assert turn.outcome is outcome
    assert outcome.directive is TurnDirective.end_turn
    assert outcome.reason == "terminal_tool_forced_exhausted"
    assert calls == ["complete=terminal_tool_forced_exhausted"]


async def test_an_exception_of_the_hosts_record_partial_attempt_leaves_the_policy() -> None:
    from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective, TurnFlags
    from protocore.runtime.query import _CORE_TURN_POLICIES, _turn_at

    engine = _engine()
    engine.history = [_user("Write the essay")]
    before = list(engine.history)

    def record() -> None:
        raise LookupError("the partial could not be kept")

    turn = _turn_at(
        engine,
        TurnFlags(),
        TurnCoordinate.output_truncated,
        turn_budget=10,
        finish_reason="length",
        text_emitted=True,
        record_partial_attempt=record,
    )
    with pytest.raises(LookupError, match="the partial could not be kept"):
        [event async for event in _CORE_TURN_POLICIES.apply(turn)]
    # Raised before the policy went on: no resume prompt, no restart.
    assert list(engine.history) == before
    assert turn.outcome.directive is TurnDirective.proceed


async def test_a_consultation_closed_after_its_first_event_leaves_what_it_wrote() -> None:
    # The reference's policy sets the outcome before it yields the first
    # event (`terminal_nudge.py:143-147`): a consumer that stops there reads
    # the policy's outcome, as on the pin.
    from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective, TurnFlags
    from protocore.runtime.events import EventType, TurnEvent
    from protocore.runtime.query import _turn_at
    from protocore.runtime.turn_policies.terminal_nudge import (
        ForcedTerminalCall,
        TerminalNudgePolicy,
    )

    import asyncio

    async def complete(_engine: Any, reason: str) -> Any:
        yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"reason": reason})
        # The consultation is still running when the consumer stops.
        await asyncio.Event().wait()
        yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"reason": "second"})

    forced = ForcedTerminalCall(
        answer_delivered=lambda _e: True,
        tool_registered=lambda _e: True,
        arm=lambda _e: True,
        armed=lambda _e: True,
        release=lambda _e: None,
        question_pending=lambda _e: False,
        working_again=lambda _e: False,
        work_requested=lambda _e: False,
        write_first_before_sealing=lambda _e: False,
        slot_taken=lambda _e: False,
        charge=lambda _e: 1,
        set_mode=lambda _e, _mode: None,
        exhausted=lambda _e: True,
        complete=complete,
    )
    policy = TerminalNudgePolicy(
        required=lambda _e: True,
        append=lambda _e: None,
        state_change=lambda _e, _r: TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={}),
        forced=forced,
    )
    turn = _turn_at(_engine(), TurnFlags(), TurnCoordinate.turn_start, turn_budget=10)
    outcome = turn.outcome
    events = policy.apply(turn)
    async for event in events:
        assert event.payload["reason"] == "terminal_tool_forced_exhausted"
        break
    await events.aclose()
    assert turn.outcome is outcome
    assert outcome.directive is TurnDirective.end_turn
    assert outcome.reason == "terminal_tool_forced_exhausted"
