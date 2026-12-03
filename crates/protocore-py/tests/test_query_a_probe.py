# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions asked of the query-a names of ``protocore.runtime.query``.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_query_a_parity.py`` runs it twice and compares.

Every case builds what it asks about afresh (an engine of its own), calls one
name with ordinary and edge inputs and reports the value, the exception (type
and message) and what the call left behind on the engine.
"""
from __future__ import annotations

import json
import logging
import sys
import warnings
from typing import Any, Callable

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def plain(value: Any) -> Any:
    """A JSON form of an answer that both sides can make."""
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, (list, tuple)) or type(value).__name__ == "_EngineStateList":
        return [plain(v) for v in value]
    if isinstance(value, (set, frozenset)):
        return sorted(plain(v) for v in value)
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if hasattr(value, "model_dump"):
        return [type(value).__name__, plain(value.model_dump(mode="json"))]
    if hasattr(value, "pattern") and hasattr(value, "flags"):
        return ["pattern", value.pattern, int(value.flags)]
    if hasattr(value, "value") and type(value).__module__.startswith("protocore"):
        return [type(value).__name__, value.value]
    return [type(value).__name__, repr(value)]


def call(fn: Callable[[], Any]) -> Any:
    try:
        return ["ok", plain(fn())]
    except BaseException as exc:  # noqa: BLE001 - the answer is the exception
        return ["raised", type(exc).__name__, str(exc)]


def event(e: Any) -> Any:
    if e is None:
        return None
    payload = {k: v for k, v in dict(e.payload).items() if k not in {"timestamp", "server_time"}}
    return [e.type.value, e.run_id, plain(payload)]


def history(engine: Any) -> Any:
    return [
        [m.role.value, plain([b.model_dump(mode="json") for b in m.content_blocks]), plain(dict(m.metadata))]
        for m in engine.history
    ]


def ask() -> dict[str, Any]:
    import protocore.runtime.query as q
    from protocore.contracts.interrupt import InterruptKind, PendingInterrupt
    from protocore.contracts.llm import LLMContextWindowExceeded, ProviderDeltaKind, ProviderFailure
    from protocore.contracts.middleware import LifecycleOutcome, LifecycleVerdict
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective, TurnPolicyOutcome
    from protocore.contracts.types import (
        HookEvent,
        Message,
        MessageRole,
        TextBlock,
        ToolCall,
        ToolResultBlock,
        ToolUseBlock,
    )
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

    logging.disable(logging.CRITICAL)

    def engine(**rc: Any) -> QueryEngine:
        terminal = rc.pop("terminal_tool_name", None)
        return QueryEngine(
            config=QueryEngineConfig(
                run_id="run-1",
                tenant_id="t",
                session_id="s",
                model_name="m",
                rc=LoopConstants(model_context_window=4096, **rc),
                expected_terminal_tool=terminal,
            ),
            llm_provider=InMemoryLLMProvider(),
            tool_registry=InMemoryToolRegistry(),
            event_stream=InMemoryEventStream(),
            hook_manager=InMemoryHookManager(),
            skill_store=InMemorySkillStore(),
            blob_store=InMemoryBlobStore(),
        )

    def use(call_id: str, name: str = "Read", args: str = "{}") -> Message:
        return Message(
            role=MessageRole.assistant,
            content_blocks=[ToolUseBlock(tool_call_id=call_id, name=name, arguments_json=args)],
        )

    out: dict[str, Any] = {}

    # ---- constants and module values ------------------------------------------
    for name in (
        "_ANSWER_REFUSAL_KINDS",
        "_FINALIZATION_REASON_MAX_LEN",
        "_FINISH_SEAMS",
        "_RUNTIME_INTERNAL_METADATA_PREFIX",
        "_TERMINAL_ANSWER_REFS_KEY",
        "_TERMINAL_ANSWER_REFS_LEGACY_ALIAS",
        "_TERMINAL_CANDIDATE_REVETO_FALLBACK",
        "_TOOL_CALL_ID_METADATA_KEY",
        "_COMMAND_NAME_PATTERN",
        "_FINALIZATION_REASON_TOKEN_RE",
    ):
        out[f"const.{name}"] = call(lambda name=name: getattr(q, name))
    out["const._logger"] = call(lambda: [q._logger.name, type(q._logger).__name__])
    for text in ("ok", "a b_c.d-e", "", " lead", "x\n", "ü", "a" * 70, "9z"):
        out[f"re.reason.{text!r}"] = call(lambda t=text: bool(q._FINALIZATION_REASON_TOKEN_RE.match(t)))
    for text in ("<command-name>deploy</command-name>", "<COMMAND-NAME> x </command-name>", "<command-name></command-name>", "go"):
        out[f"re.command.{text!r}"] = call(lambda t=text: q._COMMAND_NAME_PATTERN.findall(t))

    # ---- the two dataclasses -----------------------------------------------------
    B, A = q._BackgroundWakeOutcome, q._ToolSurfaceAdvert
    out["dc.bwo.default"] = call(lambda: repr(B()))
    out["dc.bwo.args"] = call(lambda: repr(B(("a", "b"), "no_pool_bound")))
    out["dc.bwo.eq"] = call(lambda: [B(("a",)) == B(("a",)), hash(B(("a",))) == hash(B(("a",)))])
    out["dc.bwo.frozen"] = call(lambda: setattr(B(), "task_ids", ()))
    out["dc.bwo.slots"] = call(lambda: [B.__slots__, B.__match_args__, B.__module__, B.__qualname__])
    out["dc.bwo.extra"] = call(lambda: B((), "", 3))
    out["dc.tsa.args"] = call(lambda: repr(A({"x": 1}, "d", "model", True)))
    out["dc.tsa.missing"] = call(lambda: A({}, "d"))
    out["dc.tsa.kw"] = call(lambda: A(payload={}, digest="d", audience="a", describes=False) == A({}, "d", "a", False))
    out["dc.tsa.fields"] = call(lambda: [f.name for f in __import__("dataclasses").fields(A)])

    # ---- functions of values ------------------------------------------------------
    for answer, path in (
        ("see src/app.py", "src/app.py"),
        ("see SRC\\APP.PY", " src/app.py/ "),
        ("nothing", "a.txt"),
        ("", ""),
        ("x", "/"),
    ):
        out[f"fn.answer_names_file.{answer!r}.{path!r}"] = call(lambda a=answer, p=path: q._answer_names_file(a, p))
    out["fn.answer_names_file.bad"] = call(lambda: q._answer_names_file(3, "x"))
    for key in ("tool_call_id", "protocore.x", "protocore", "user", "", 5):
        out[f"fn.internal_key.{key!r}"] = call(lambda k=key: q._is_runtime_internal_metadata_key(k))
    for name in ("Read", "", 7):
        out[f"fn.breaker_text.{name!r}"] = call(lambda n=name: q._circuit_breaker_corrective_text(n))
    for kind in (ProviderDeltaKind.thinking, ProviderDeltaKind.text, "thinking"):
        for inter in (False, True, 0, 1):
            for prefix in (None, False, True):
                kwargs = {"tool_interleaved": inter}
                if prefix is not None:
                    kwargs["narration_prefix"] = prefix
                out[f"fn.visibility.{kind!r}.{inter!r}.{prefix!r}"] = call(
                    lambda k=kind, kw=kwargs: q._content_block_visibility(k, **kw))
    out["fn.visibility.positional"] = call(lambda: q._content_block_visibility(ProviderDeltaKind.text, True))
    for prior in (-1, 0, 1, 2, 5, 50):
        out[f"fn.lowered_header_budget.{prior}"] = call(lambda p=prior: q._lowered_header_budget(LoopConstants(), p))

    class Reason:
        value = "rate_limited"

    class Classified:
        def __init__(self, reason: Any) -> None:
            self.reason = reason

    class Exc(Exception):
        def __init__(self, classified: Any) -> None:
            self.classified = classified

    for label, exc in (
        ("none", ValueError("x")),
        ("no_reason", Exc(Classified(None))),
        ("value", Exc(Classified(Reason()))),
        ("str", Exc(Classified("timeout"))),
        ("int", Exc(Classified(5))),
        ("pf", Exc(ProviderFailure(reason="timeout", retryable=True))),
    ):
        out[f"fn.classified_reason.{label}"] = call(lambda e=exc: q._classified_failure_reason(e))

    def inserted(history: list, **kw: Any) -> Any:
        ok = q._insert_tool_result_after_use(history, **kw)
        return [ok, [[m.role.value, [b.model_dump(mode="json") for b in m.content_blocks]] for m in history]]

    base = [Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]), use("c1"), use("c2"),
            Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])]
    out["fn.insert.found"] = call(lambda: inserted(list(base), tool_call_id="c1", content="r", is_error=False))
    out["fn.insert.meta"] = call(lambda: inserted(list(base), tool_call_id="c2", content="r", is_error=True,
                                                  metadata={"k": 1}))
    out["fn.insert.missing"] = call(lambda: inserted(list(base), tool_call_id="zz", content="r", is_error=False))
    out["fn.insert.empty"] = call(lambda: inserted([], tool_call_id="c1", content="r", is_error=False))
    out["fn.insert.identity"] = call(lambda: (lambda h: (q._insert_tool_result_after_use(
        h, tool_call_id="c1", content="r", is_error=False), h[1] is base[1], h[3] is base[2]))(list(base)))
    out["fn.insert.positional"] = call(lambda: q._insert_tool_result_after_use([], "c1", "r", False))

    from protocore.runtime.context.manager import ContextBundle  # noqa: F401 - the type the turn passes

    def transform(payload: Any) -> Any:
        import dataclasses

        @dataclasses.dataclass(frozen=True)
        class Ctx:
            system_prompt_sections: tuple = ("a",)
            active_language: str = "en"
            other: int = 1

        ctx = Ctx()
        made = q._apply_context_transform(ctx, payload)
        return [made is ctx, list(made.system_prompt_sections), made.active_language, made.other]

    for label, payload in (
        ("empty", {}),
        ("sections", {"system_prompt_sections": ["x", "y"]}),
        ("same", {"system_prompt_sections": ["a"], "active_language": "en"}),
        ("tuple", {"system_prompt_sections": ("x",)}),
        ("mixed", {"system_prompt_sections": ["x", 1]}),
        ("lang", {"active_language": "ru"}),
        ("lang_empty", {"active_language": ""}),
        ("lang_int", {"active_language": 3}),
        ("both", {"system_prompt_sections": [], "active_language": "de"}),
    ):
        out[f"fn.context_transform.{label}"] = call(lambda p=payload: transform(p))

    class Turn:
        def __init__(self, directive: Any) -> None:
            self.outcome = TurnPolicyOutcome(directive=directive)
            self.coordinate = TurnCoordinate.terminal_tool_finish

    for directive in TurnDirective:
        out[f"fn.finish_taken_over.{directive.value}"] = call(lambda d=directive: q._finish_taken_over(Turn(d)))
    out["fn.finish_taken_over.restart.args"] = call(
        lambda: (lambda: q._finish_taken_over(Turn(TurnDirective.restart_turn)))())
    try:
        q._finish_taken_over(Turn(TurnDirective.restart_turn))
    except Exception as exc:  # noqa: BLE001
        out["fn.finish_taken_over.restart.attrs"] = [type(exc).__name__, plain(exc.args)]

    for label, block, names in (
        ("refusal", ToolResultBlock(tool_call_id="t", content="x", is_error=True,
                                    metadata={"refusal_kind": "needs_work"}), {"t": "finish"}),
        ("plain", ToolResultBlock(tool_call_id="t", content="x"), {"t": "finish"}),
        ("other_tool", ToolResultBlock(tool_call_id="t", content="x", is_error=True,
                                       metadata={"refusal_kind": "needs_work"}), {"t": "Read"}),
        ("unknown_call", ToolResultBlock(tool_call_id="u", content="x", is_error=True), {}),
    ):
        out[f"fn.needs_work.{label}"] = call(lambda b=block, n=names: q._is_needs_work_refusal(b, "finish", n))

    # ---- the engine's counters ----------------------------------------------------
    counters = {
        "_charge_loop_guard_nudge": "_loop_guard_nudge_count",
        "_charge_output_recovery": "_max_output_recovery_count",
        "_charge_post_tool_nudge": "_post_tool_empty_nudge_count",
        "_charge_reasoning_cut_round": "_reasoning_length_cut_count",
        "_charge_transient_retry": "_transient_stream_retry_count",
        "_charge_truncation_recovery": "_tool_call_truncated_recovery_count",
        "_charge_pointer_answer_repair": "_pointer_answer_repair_attempts",
    }
    for fn, attr in counters.items():
        e = engine()
        out[f"eng.{fn}"] = call(lambda e=e, fn=fn, attr=attr: [getattr(q, fn)(e), getattr(q, fn)(e), getattr(e, attr)])
    e = engine()
    out["eng.loop_guard_spent"] = call(lambda: [q._loop_guard_nudges_spent(e), q._charge_loop_guard_nudge(e),
                                               q._loop_guard_nudges_spent(e)])
    e = engine()
    out["eng.empty_rounds"] = call(lambda: [q._empty_rounds_spent(e), q._charge_empty_round(e),
                                            q._charge_empty_round(e), q._empty_rounds_spent(e)])
    e = engine(max_consecutive_empty_responses=1, recovery_budget_max_attempts=1)
    out["eng.empty_rounds.budget"] = call(lambda: [q._charge_empty_round(e), q._charge_empty_round(e),
                                                   q._charge_empty_round(e)])
    e = engine()
    out["eng.redrives"] = call(lambda: [q._empty_completion_redrives_spent(e), q._charge_empty_completion_redrive(e),
                                        q._empty_completion_redrives_spent(e), e._empty_completion_redrive_count])
    e = engine(recovery_budget_max_attempts=0)
    out["eng.redrives.budget"] = call(lambda: [q._charge_empty_completion_redrive(e),
                                               q._empty_completion_redrives_spent(e)])
    e = engine(recovery_budget_max_attempts=2)
    out["eng.transient_draw"] = call(lambda: [q._draw_transient_retry(e) for _ in range(4)])
    out["eng.chain_rung"] = call(lambda: q._current_chain_rung(engine()))
    e = engine()
    e.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello " * 50)]))
    out["eng.prompt_tokens"] = call(lambda: [q._current_prompt_tokens(engine()), q._current_prompt_tokens(e)])
    e = engine()
    out["eng.lift"] = call(lambda: (setattr(e, "_proactive_suspension_gates_left", 3),
                                    q._lift_proactive_suspension(e), e._proactive_suspension_gates_left))
    e = engine()
    out["eng.run_work_tokens"] = call(lambda: (q._charge_run_work_tokens(e, input_tokens=5, output_tokens=7),
                                               q._charge_run_work_tokens(e, input_tokens=1, output_tokens=0),
                                               e.run_state.run_work_ledger.tokens_charged))
    out["eng.run_work_tokens.positional"] = call(lambda: q._charge_run_work_tokens(engine(), 1, 2))
    out["eng.not_an_engine"] = call(lambda: q._charge_loop_guard_nudge(object()))

    # ---- the forced terminal call ---------------------------------------------------
    for label, rc in (("off", {}), ("on", {"terminal_tool_name": "finish"})):
        e = engine(**rc)
        out[f"forced.{label}.arm"] = call(lambda e=e: [q._arm_forced_terminal_call(e), q._arm_forced_terminal_call(e),
                                                       q._forcing_this_request(e)])
        out[f"forced.{label}.admits"] = call(lambda e=e: [q._forced_terminal_admits(e, "finish"),
                                                          q._forced_terminal_admits(e, "Read")])
        calls = [ToolCall(id="1", name="Read", arguments={}), ToolCall(id="2", name="finish", arguments={})]
        out[f"forced.{label}.drop"] = call(lambda e=e, c=calls: [x.id for x in
                                                                q._drop_calls_a_forced_turn_does_not_admit(e, c)])
        out[f"forced.{label}.drop.identity"] = call(
            lambda e=e, c=calls: all(any(x is y for y in c) for x in q._drop_calls_a_forced_turn_does_not_admit(e, c)))
        for fn in ("_forced_terminal_question_pending", "_forced_terminal_working_again",
                   "_forced_terminal_work_requested", "_forced_terminal_write_first_before_sealing",
                   "_forced_terminal_slot_taken", "_answer_narration_split_active"):
            out[f"forced.{label}.{fn}"] = call(lambda e=e, fn=fn: getattr(q, fn)(e))

    # ---- a context-window rejection ---------------------------------------------------
    for label, kw in (
        ("sized", {"context_window": 4096, "input_tokens": 4000, "requested_output_tokens": 1000}),
        ("unsized", {}),
        ("small", {"context_window": 4096, "input_tokens": 100, "requested_output_tokens": 50}),
    ):
        def rejection(kw=kw) -> Any:
            exc = LLMContextWindowExceeded("too long", **kw)
            e = engine()
            return [q._context_overflow_rejected_wire_cap(e, exc), q._context_overflow_retry_cap(e, exc),
                    q._calibrate_from_context_rejection(e, exc), e.config.rc.token_estimate_calibration]

        out[f"overflow.{label}"] = call(rejection)

    # ---- truncated calls ----------------------------------------------------------------
    for label, tc in (
        ("write", ToolCall(id="1", name="Write", arguments={"path": "a.txt", "content": "x"})),
        ("read", ToolCall(id="1", name="Read", arguments={"path": "a.txt"})),
    ):
        e = engine()
        out[f"trunc.{label}.is_mutation"] = call(lambda e=e, tc=tc: q._is_content_mutation_truncation(e, tc))
        out[f"trunc.{label}.text"] = call(lambda e=e, tc=tc: q._build_truncation_chunk_recovery_text(e, [tc]))

    # ---- the tool round -----------------------------------------------------------------
    for cap in (0, 1, 2, 5):
        e = engine(max_tool_calls_per_turn=cap)
        calls = [ToolCall(id=str(i), name="Read", arguments={}) for i in range(3)]
        out[f"round.not_admitted.{cap}"] = call(
            lambda e=e, c=calls: q._calls_not_admitted(e, c, whole_message=False))
        out[f"round.not_admitted.whole.{cap}"] = call(
            lambda e=e, c=calls: q._calls_not_admitted(e, c, whole_message=True))
        out[f"round.admit.{cap}"] = call(lambda e=e, c=calls: (
            q._admit_tool_calls(e, c), dict(e._unadmitted_tool_calls), e._message_calls_admitted))
    # The marks of a message's count, and the wind-down's refusal of a whole message.
    e = engine(max_tool_calls_per_turn=3)
    out["round.carry_message_calls"] = call(lambda: (q._carry_message_calls(e), e._message_calls_carried))
    out["round.hold_message_calls"] = call(lambda: (q._release_message_calls(e), q._hold_message_calls(e), e._message_calls_carried))
    out["round.release_message_calls"] = call(lambda: (q._release_message_calls(e), e._message_calls_carried))
    out["round.wind_down_refuses_every_call"] = call(
        lambda: q._wind_down_refuses_every_call(e, [ToolCall(id="1", name="Read", arguments={})]))
    out["round.end_message_with_results"] = call(
        lambda: [type(q._end_message_with_results).__name__, q._MessageEnd(1, None).leave])
    e = engine()
    out["round.delegation_tool"] = call(lambda: q._delegation_tool(e, ToolCall(id="1", name="Read", arguments={})))
    out["round.child_run_start"] = call(
        lambda: q._charge_child_run_start(e, ToolCall(id="1", name="Read", arguments={})))
    from protocore.runtime.events import EventType, TurnEvent
    from protocore.runtime.intent import IntentRecord
    from protocore.runtime.tool_dispatch import DispatchOutcome

    rd = ToolCall(id="1", name="Read", arguments={"path": "a"})

    def outcome(is_error: bool, **kw: Any) -> DispatchOutcome:
        return DispatchOutcome(tool_call=rd, success=not is_error, content="c", is_error=is_error, **kw)

    def breaker(seq: list[bool], cap: int = 2) -> Any:
        e = engine(max_consecutive_tool_errors=cap)
        return [q._circuit_breaker_track_and_maybe_trip(e, rd, outcome(err)) for err in seq]

    out["round.breaker.trip"] = call(lambda: breaker([True, True, True, True]))
    out["round.breaker.reset"] = call(lambda: breaker([True, False, True, True]))
    out["round.breaker.ok"] = call(lambda: breaker([False]))
    for label, oc in (("none", None), ("ok", outcome(False)), ("err", outcome(True))):
        for tool in ("Read", "finish"):
            out[f"round.outcome_terminal.{label}.{tool}"] = call(lambda oc=oc, t=tool: q._dispatch_outcome_is_terminal(
                oc, engine=engine(terminal_tool_name="finish"), tool_name=t))
    intent = IntentRecord(operation_id="op", tool_name="Read", tool_call_id="1", reserved_result_ids=["1"],
                          replay="never")
    out["round.invocation.no_outcome"] = call(lambda: q._invocation_record(engine(), rd, intent))
    out["round.invocation.outcome"] = call(lambda: q._invocation_record(engine(), rd, intent, outcome=outcome(True)))
    out["round.evidence.none"] = call(lambda: (lambda o: q._ingest_tool_evidence(engine(), o) is o)(outcome(False)))
    e = engine()
    other = IntentRecord(operation_id="op2", tool_name="Read", tool_call_id="2", reserved_result_ids=["2"],
                         replay="never")
    out["round.forget_intent"] = call(lambda: (setattr(e, "open_intents", [intent, other]),
                                               q._forget_intent(e, intent),
                                               [i.operation_id for i in e.open_intents],
                                               q._forget_intent(e, intent),
                                               [i.operation_id for i in e.open_intents])[2:])

    def pending(**payload: Any) -> TurnEvent:
        return TurnEvent(type=EventType.TOOL_CALL_PENDING, run_id="r", payload=payload)

    for label, buffered in (
        ("empty", []),
        ("match", [pending(tool_call_id="1", tool_name="Read")]),
        ("other_name", [pending(tool_call_id="1", tool_name="Write")]),
        ("other_id", [pending(tool_call_id="9", tool_name="Read")]),
        ("no_id", [pending(tool_name="Write")]),
        ("not_pending", [TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"tool_call_id": "9"})]),
    ):
        out[f"round.pause_envelope.{label}"] = call(lambda b=buffered: q._assert_pause_envelope_matches_intent(
            intent, b))
    out["round.rules_from_tool"] = call(lambda: (q._activate_rules_from_tool(
        e, ToolCall(id="1", name="Read", arguments={"path": "x.py"})), list(e._pending_rules_activated)))
    out["round.replay_metadata"] = call(lambda: q._build_replay_metadata(engine(), "Read"))
    out["round.lifecycle_registry"] = call(lambda: type(q._lifecycle_registry(engine())).__name__)
    out["round.lifecycle_registry.off"] = call(lambda: type(q._lifecycle_registry(engine(typed_hooks_enabled=False))).__name__)
    out["round.effective_policies"] = call(lambda: q._effective_policies(engine()) is q._CORE_TURN_POLICIES)

    def installed() -> Any:
        from protocore.runtime.turn_policies import TurnPolicyRegistry

        e = engine()
        e.turn_policies = TurnPolicyRegistry([])
        made = q._effective_policies(e)
        return [type(made).__name__, made is q._CORE_TURN_POLICIES]

    out["round.effective_policies.installed"] = call(installed)

    # ---- events and appends --------------------------------------------------------------
    for fn in ("_append_thinking_continue_prompt", "_append_reasoning_cut_nudge", "_append_post_tool_empty_nudge",
               "_append_empty_completion_redrive_nudge", "_append_answer_floor_repair_turn"):
        e = engine()
        out[f"append.{fn}"] = call(lambda e=e, fn=fn: (getattr(q, fn)(e), history(e))[1])
    for label, kw in (("unknown", {"cause": "nope"}), ("plain", {"cause": "max_turns"}), ("detail", {"cause": "max_turns", "detail": "d"}),
                      ("failure", {"cause": "provider_error",
                                   "failure": ProviderFailure(reason="timeout", retryable=True)})):
        for on in (False, True):
            e = engine(soft_stop_enabled=on)
            out[f"soft_stop.{label}.{on}"] = call(
                lambda e=e, kw=kw: [[event(x) for x in q._enter_soft_stop(e, **kw)],
                                    [event(x) for x in q._enter_soft_stop(e, **kw)]])
    e = engine()
    out["event.state_change"] = call(lambda: event(q._emit_state_change(e, LoopState.PENDING, LoopState.RUNNING,
                                                                      reason="r")))
    out["event.state_change.positional_reason"] = call(
        lambda: q._emit_state_change(e, LoopState.PENDING, LoopState.RUNNING, "r"))
    out["event.hook_denied"] = call(lambda: [event(q._hook_denied_stop(
        e, HookEvent.request_prepare, LifecycleOutcome(verdict=LifecycleVerdict.deny, reason="no"))), e.state.value])
    out["event.interrupt_parked"] = call(lambda: event(q._interrupt_parked_event(engine(), PendingInterrupt(
        interrupt_id="i", kind=InterruptKind.approval, tool_call_id="c", tool_name="Read", payload={}))))
    e = engine()
    out["log.answer_floor"] = call(lambda: [q._log_answer_floor_repair(e, None, 1),
                                            q._log_answer_floor_repair(e, ("a.md", 10, 100), 2)])
    out["log.output_budget"] = call(lambda: q._log_output_token_budget_exhausted(e, 10, 5, 3))
    for label, enabled in (("off", False), ("on", True)):
        for kind in ("steer", "follow_up"):
            e = engine(steer_follow_up_enabled=enabled)
            setattr(e, f"_{kind}_queue", [{"id": "a", "kind": kind, "text": "a"}, {"id": "b", "kind": kind, "text": "b"}])
            fn = q._inject_steer_into_history if kind == "steer" else q._inject_follow_up_into_history
            out[f"queue.{label}.{kind}"] = call(lambda e=e, fn=fn, kind=kind: [
                event(fn(e)), history(e), plain(getattr(e, f"_{kind}_queue"))])
        e = engine(steer_follow_up_enabled=enabled)
        for mode in ("all", "one-at-a-time"):
            out[f"queue.{label}.raw.{mode}"] = call(lambda e=e, mode=mode: [event(q._inject_queue_into_history(
                e, kind="steer", raw_queue=[{"id": "x", "kind": "steer", "text": "x"}, {"id": "y", "kind": "steer", "text": "y"}], mode=mode)), history(e),
                plain(e._steer_queue)])
        out[f"queue.{label}.raw.empty"] = call(lambda e=e: q._inject_queue_into_history(
            e, kind="follow_up", raw_queue=[], mode="all"))
    e = engine()
    e.history.extend([Message(role=MessageRole.user, content_blocks=[TextBlock(text="q")]), use("c1"),
                      Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id="c1", content="r")])])
    out["llm_history"] = call(lambda: (lambda v: [[m.role.value for m in v[0]], v[1],
                                                  [m is h for m, h in zip(v[0], e.history)]])(q._llm_history(e)))
    e = engine()
    out["ensure_dispatcher"] = call(lambda: (lambda d: [type(d).__name__, q._ensure_tool_dispatcher(e) is d,
                                                        e._tool_dispatcher is d])(q._ensure_tool_dispatcher(e)))
    # ---- async generators that drive part of a turn ---------------------------------
    import asyncio

    def drained(gen: Any, full: bool = True) -> Any:
        async def run() -> list:
            return [event(e) if full else e.type.value async for e in gen]

        return asyncio.run(run())

    def ended(make: Callable[[QueryEngine], Any], full: bool = True, **rc: Any) -> Any:
        e = engine(**rc)
        e.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="q")]))
        e.history.append(use("c1"))
        events = drained(make(e), full)
        return [events, e.state.value, history(e)]

    out["gen.voluntary_completion"] = call(lambda: ended(q._emit_voluntary_completion))
    out["gen.voluntary_completion.soft_stop"] = call(lambda: ended(
        lambda e: (q._enter_soft_stop(e, cause="max_turns"), q._emit_voluntary_completion(e))[1],
        soft_stop_enabled=True))
    out["gen.cancel_teardown"] = call(lambda: ended(q._emit_dispatch_cancel_teardown))
    out["gen.empty_completion_terminal"] = call(lambda: ended(q._emit_empty_completion_terminal))
    out["gen.tool_precondition_terminal"] = call(lambda: ended(q._emit_tool_precondition_terminal))
    out["gen.context_window_exceeded"] = call(lambda: ended(lambda e: q._handle_context_window_exceeded(
        e, LLMContextWindowExceeded("too long", context_window=4096, input_tokens=5000,
                                    requested_output_tokens=1000)), full=False))
    out["gen.context_window_exceeded.running"] = call(lambda: ended(lambda e: (
        e.transition_to(LoopState.RUNNING), q._handle_context_window_exceeded(
            e, LLMContextWindowExceeded("too long", context_window=4096, input_tokens=5000,
                                        requested_output_tokens=1000)))[1], full=False))
    out["gen.drive_turn"] = call(lambda: ended(q._drive_turn, full=False)[:2])
    out["gen.not_an_engine"] = call(lambda: drained(q._drive_turn(object())))

    ask_more(out, q, engine, use, history, event, drained, call, plain)
    return out


def ask_more(out: dict, q: Any, engine: Callable, use: Callable, history: Callable, event: Callable,
             drained: Callable, call: Callable, plain: Callable) -> None:
    """The names built over the turn's drives that hand back a value, the policy seams and the core set."""
    import asyncio

    from protocore.contracts.llm import (
        LLMRateLimitError,
        LLMStreamEvent,
        ProviderDelta,
        ProviderDeltaKind,
    )
    from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective, TurnFlags
    from protocore.contracts.types import Message, MessageRole, SkillManifest, TextBlock, ToolCall
    from protocore.runtime.events import EventType, TurnEvent
    from protocore.runtime.intent import IntentRecord
    from protocore.runtime.loop_state import LoopState
    from protocore.runtime.tool_dispatch import DispatchOutcome
    from protocore.runtime.turn_policies import TurnPolicyRegistry

    def run(coro: Any) -> Any:
        return asyncio.run(_awaited(coro))

    async def _awaited(coro: Any) -> Any:
        return await coro

    def started(**rc: Any) -> Any:
        e = engine(**rc)
        e.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="q")]))
        e.history.append(use("c1"))
        e.transition_to(LoopState.RUNNING)
        return e

    def leftover(e: Any) -> Any:
        return [e.state.value, history(e)]

    # ---- the core's set and the merge ------------------------------------------------
    core = q._CORE_TURN_POLICIES
    out["core.type"] = call(lambda: [type(core).__name__, isinstance(core, TurnPolicyRegistry)])
    out["core.policies"] = call(lambda: [[type(p).__name__, p.name] for p in core.policies])
    out["core.at"] = call(lambda: {c.value: [p.name for p in core.at(c)] for c in TurnCoordinate})
    out["core.callables"] = call(lambda: [
        core.policies[0]._seal is q._maybe_seal_longfile_at_voluntary_finish,
        core.policies[0]._drive is q._maybe_drive_longfile_convergence,
        [p for p in core.policies if p.name == "cancellation"][0]._teardown is q._emit_dispatch_cancel_teardown,
    ])

    class Finish:
        name = "terminal_tool_finish"
        coordinates = frozenset({TurnCoordinate.terminal_tool_finish})

        def __init__(self, directive: Any = TurnDirective.proceed, reason: str = "") -> None:
            self.directive, self.reason = directive, reason

        async def apply(self, turn: Any) -> Any:
            yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"by": "host", "seen": turn.coordinate.value})
            turn.outcome.directive = self.directive
            turn.outcome.reason = self.reason
            turn.outcome.extra_turn = True

    class Cancel(Finish):
        name = "cancellation"
        coordinates = frozenset({TurnCoordinate.cancel_checkpoint})

    def merged() -> Any:
        e = engine()
        host = Finish()
        e.turn_policies = TurnPolicyRegistry([host])
        made = q._effective_policies(e)
        kept = [p for p in made.policies if p.name != "terminal_tool_finish"]
        core_kept = [p for p in core.policies if p.name != "terminal_tool_finish"]
        return [type(made).__name__, [p.name for p in made.policies],
                [p for p in made.policies if p.name == "terminal_tool_finish"][0] is host,
                all(a is b for a, b in zip(kept, core_kept)),
                [p.name for p in made.at(TurnCoordinate.terminal_tool_finish)]]

    out["core.merged"] = call(merged)
    out["core.merged.unknown"] = call(lambda: core.merged_with(TurnPolicyRegistry([type(
        "X", (), {"name": "nope", "coordinates": frozenset()})()])))

    # ---- the seams that consult a set ----------------------------------------------
    def consulted(fn: Any, e: Any, policies: Any, flags: Any = None) -> Any:
        flags = flags if flags is not None else TurnFlags()
        events = drained(fn(e, flags, policies))
        return [events, flags.terminal_yielded, flags.terminal_tool_completed, *leftover(e)]

    out["cancel.core.running"] = call(lambda: consulted(q._cancel_checkpoint, started(), core))
    out["cancel.core.stopped"] = call(lambda: (lambda e: (e.stop(), consulted(q._cancel_checkpoint, e, core))[1])(
        started()))
    out["cancel.host.end"] = call(lambda: consulted(q._cancel_checkpoint, started(),
                                                    TurnPolicyRegistry([Cancel(TurnDirective.end_turn, "stop")])))
    out["cancel.host.proceed"] = call(lambda: consulted(q._cancel_checkpoint, started(),
                                                        TurnPolicyRegistry([Cancel()])))
    out["cancel.empty"] = call(lambda: consulted(q._cancel_checkpoint, started(), TurnPolicyRegistry([])))

    def effective_stopped() -> Any:
        e = started()
        e.turn_policies = TurnPolicyRegistry([Finish()])
        e.stop()
        return consulted(q._cancel_checkpoint, e, q._effective_policies(e))

    out["cancel.effective.stopped"] = call(effective_stopped)
    out["finish.core"] = call(lambda: consulted(q._complete_via_terminal_tool, started(), core))
    out["finish.host.end"] = call(lambda: consulted(q._complete_via_terminal_tool, started(),
                                                    TurnPolicyRegistry([Finish(TurnDirective.end_turn, "done")])))
    out["finish.host.restart"] = call(lambda: consulted(q._complete_via_terminal_tool, started(),
                                                        TurnPolicyRegistry([Finish(TurnDirective.restart_turn)])))

    def effective_finish() -> Any:
        e = started()
        e.turn_policies = TurnPolicyRegistry([Finish(TurnDirective.end_turn, "host")])
        return consulted(q._complete_via_terminal_tool, e, q._effective_policies(e))

    out["finish.effective.host"] = call(effective_finish)

    def outcome_after(policies: Any) -> Any:
        e = started()
        turn = q._turn_at(e, TurnFlags(), TurnCoordinate.terminal_tool_finish)
        events = drained(policies.apply(turn))
        o = turn.outcome
        return [events, o.directive.value, o.reason, o.extra_turn, o.turn_budget]

    def core_object(replace: bool) -> Any:
        policy = [p for p in core.policies if p.name == "cancellation"][0]
        kept = policy._teardown

        async def mine(engine: Any) -> Any:
            yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"by": "replaced"})

        e = started()
        e.stop()
        turn = q._turn_at(e, TurnFlags(), TurnCoordinate.cancel_checkpoint)
        if replace:
            policy._teardown = mine
        try:
            events = drained(policy.apply(turn))
        finally:
            policy._teardown = kept
        return [events, turn.outcome.directive.value, turn.outcome.reason, *leftover(e)]

    out["core.object.apply"] = call(lambda: core_object(False))
    out["core.object.replaced"] = call(lambda: core_object(True))

    def installed_turn(host: bool) -> Any:
        e = engine()
        if host:
            e.turn_policies = TurnPolicyRegistry([Finish(TurnDirective.end_turn, "host")])
        e.turn_policies = q._effective_policies(e)
        e.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="q")]))
        e.llm.queue_response(text="ok")
        events = drained(q._drive_turn(e), False)
        return [events, e.state.value, len(e.turn_policies.policies)]

    out["gen.drive_turn.effective"] = call(lambda: installed_turn(False))
    out["gen.drive_turn.effective.host"] = call(lambda: installed_turn(True))
    out["registry.apply.host"] = call(lambda: outcome_after(TurnPolicyRegistry([Finish(reason="r")])))
    out["registry.apply.core"] = call(lambda: outcome_after(core))
    out["registry.apply.merged"] = call(lambda: (lambda e: (setattr(e, "turn_policies", TurnPolicyRegistry(
        [Finish(TurnDirective.end_turn, "m")])), outcome_after(q._effective_policies(e)))[1])(engine()))

    def verified(**rc: Any) -> Any:
        e = started(**rc)
        flags = TurnFlags()
        made = run(q._finalise_or_verify_first(e, flags))
        return [made, flags.terminal_tool_completed, *leftover(e)]

    out["finalise.plain"] = call(verified)
    out["finalise.terminal"] = call(lambda: verified(terminal_tool_name="finish"))

    # ---- the drives ---------------------------------------------------------------------
    def group_rules(present: bool) -> Any:
        e = started()
        if present:
            e._rules_first_tool_call_ids = {"c1": "web"}
        events = drained(q._answer_with_group_rules(e, ToolCall(id="c1", name="Read", arguments={})))
        return [events, dict(e._rules_first_tool_call_ids), *leftover(e)]

    out["gen.group_rules"] = call(lambda: group_rules(True))
    out["gen.group_rules.missing"] = call(lambda: group_rules(False))
    out["gen.background_wake"] = call(lambda: (lambda e: [drained(q._background_wake_events(e)),
                                                          e._background_detach_reported])(started()))
    for reason in ("terminal_tool_forced_exhausted", ""):
        out[f"gen.delivered.{reason!r}"] = call(lambda r=reason: (lambda e: [
            drained(q._complete_on_delivered_answer(e, r)), *leftover(e)])(started()))
        out[f"gen.preserved.{reason!r}"] = call(lambda r=reason: (lambda e: [
            drained(q._complete_run_on_preserved_answer(e, reason=r)), *leftover(e)])(started()))
    out["gen.delivered.soft_stop"] = call(lambda: (lambda e: (q._enter_soft_stop(e, cause="max_turns"), [
        drained(q._complete_on_delivered_answer(e, "x")), *leftover(e)])[1])(started(soft_stop_enabled=True)))
    out["gen.delivered.pending"] = call(lambda: (lambda e: [drained(q._complete_on_delivered_answer(e, "x")),
                                                            e.state.value])(engine()))
    out["gen.preserved.pending"] = call(lambda: (lambda e: [drained(q._complete_run_on_preserved_answer(
        e, reason="x")), e.state.value])(engine()))

    # ---- coroutines with a value -------------------------------------------------------
    rd = ToolCall(id="1", name="Read", arguments={"path": "a"})

    def admitted(content: str, metadata: Any = None, **rc: Any) -> Any:
        e = engine(**rc)
        o = DispatchOutcome(tool_call=rd, success=True, content=content, is_error=False, metadata=metadata)
        made = run(q._admit_fresh_result(e, o))
        return [made is o, type(made).__name__, made.content[:300], len(made.content),
                made.tool_call is rd, plain(made.metadata)]

    out["admit.small"] = call(lambda: admitted("hello"))
    out["admit.empty"] = call(lambda: admitted(""))
    out["admit.untrusted"] = call(lambda: admitted("hello", {"protocore.tool_output_untrusted": True}))
    out["admit.untrusted.false"] = call(lambda: admitted("hello", {"protocore.tool_output_untrusted": False}))
    out["admit.large"] = call(lambda: admitted("word " * 6000)[2:4])
    out["admit.large.untrusted"] = call(lambda: admitted("word " * 6000, {"protocore.tool_output_untrusted": True})[3])

    class Classifier:
        def __init__(self, answer: Any) -> None:
            self.answer, self.asked = answer, []

        async def choose_effort(self, request: Any) -> Any:
            self.asked.append([request.base_effort, request.model, request.run_id])
            if isinstance(self.answer, Exception):
                raise self.answer
            return self.answer

    def classified(answer: Any, twice: bool = False, live: Any = None) -> Any:
        import dataclasses

        e = engine()
        classifier = Classifier(answer)
        e.config = dataclasses.replace(e.config, reasoning_effort_classifier=classifier)
        if live is not None:
            e._live_reasoning_effort = live
        made = [event(run(q._classify_reasoning_effort(e)))]
        if twice:
            made.append(event(run(q._classify_reasoning_effort(e))))
        return [made, classifier.asked, e._classified_reasoning_effort, e._reasoning_effort_classified]

    out["effort.none"] = call(lambda: [event(run(q._classify_reasoning_effort(engine())))])
    out["effort.high"] = call(lambda: classified("high"))
    out["effort.twice"] = call(lambda: classified("low", twice=True))
    out["effort.bogus"] = call(lambda: classified("bogus"))
    out["effort.no_answer"] = call(lambda: classified(None))
    out["effort.raises"] = call(lambda: classified(ValueError("no")))
    out["effort.live"] = call(lambda: classified("high", live="low"))

    def skills(text: Any, store: str = "own") -> Any:
        e = engine()

        async def seed() -> None:
            await e.skills.upsert(e.config.account_id, SkillManifest(id="deploy", name="deploy", description="d"), "B1")
            await e.skills.upsert(e.config.account_id, SkillManifest(id="u-2", name="lint", description="l"), "B2")

        asyncio.run(seed())
        from protocore.tests_support.adapters import InMemorySkillStore

        target = e.skills if store == "own" else InMemorySkillStore()
        made = run(q._load_triggered_skill_bodies(e, target, text))
        return [type(made).__name__, [plain(b.model_dump(mode="json")) for b in made]]

    for label, text in (
        ("none", None), ("empty", ""), ("no_tags", "hello"),
        ("one", "<command-name>deploy</command-name>"),
        ("by_name", "<command-name> lint </command-name>"),
        ("missing", "<command-name>nope</command-name>"),
        ("dup", "<command-name>deploy</command-name> <COMMAND-NAME>deploy</command-name> <command-name>lint</command-name>"),
        ("int", 5), ("zero", 0), ("bytes", b"<command-name>deploy</command-name>"),
    ):
        out[f"skills.{label}"] = call(lambda t=text: skills(t))
    out["skills.other_store"] = call(lambda: skills("<command-name>deploy</command-name>", store="other"))
    out["skills.cap"] = call(lambda: (lambda e: (asyncio.run(e.skills.upsert(
        e.config.account_id, SkillManifest(id="lint", name="lint", description="l"), "B2")), [
        b.body for b in run(q._load_triggered_skill_bodies(
            e, e.skills, "<command-name>nope</command-name><command-name>lint</command-name>"))])[1])(
        engine(max_skills_per_run=1)))

    class Chain:
        def __init__(self, steps: int) -> None:
            self.steps, self.reasons = steps, []
            from protocore.tests_support.adapters import InMemoryLLMProvider

            self.provider = InMemoryLLMProvider()

        def current(self) -> Any:
            return self.provider

        def current_model_name(self) -> str:
            return f"model-{len(self.reasons)}"

        async def advance(self, *, reason: str) -> bool:
            if self.steps <= 0:
                return False
            self.steps -= 1
            self.reasons.append(reason)
            return True

        def attempted(self) -> list:
            return []

    def advanced(exc: Any, steps: int = 1, chain: bool = True, times: int = 1, **rc: Any) -> Any:
        e = engine(**rc)
        c = Chain(steps) if chain else None
        e.provider_chain = c
        made = [run(q._advance_provider_chain(e, exc, kind="rate_limit")) for _ in range(times)]
        return [made, e.config.model_name, e._provider_chain_advances, c.reasons if c else None,
                (e.llm is c.provider) if c else None]

    out["chain.none"] = call(lambda: advanced(LLMRateLimitError("slow"), chain=False))
    out["chain.rate_limit"] = call(lambda: advanced(LLMRateLimitError("slow")))
    out["chain.value_error"] = call(lambda: advanced(ValueError("x")))
    out["chain.exhausted"] = call(lambda: advanced(LLMRateLimitError("slow"), steps=0))
    out["chain.cap"] = call(lambda: advanced(LLMRateLimitError("slow"), steps=5, times=3,
                                             llm_provider_chain_max_advances=2))
    out["chain.budget"] = call(lambda: advanced(LLMRateLimitError("slow"), recovery_budget_max_attempts=0))

    # ---- the durable dispatch start ------------------------------------------------------
    def durable(replay: str, safe: bool) -> Any:
        e = engine()
        intent = IntentRecord(operation_id="op", tool_name="Write", tool_call_id="1", reserved_result_ids=["1"],
                              replay=replay, repeat_safe=safe)
        e.open_intents = [intent]
        start = q._durable_dispatch_start(e, intent)
        if start is None:
            return None
        made = run(start(ToolCall(id="1", name="Write", arguments={})))
        return [type(start).__name__ != "NoneType", made, intent.state, [i.state for i in e.open_intents]]

    out["durable.safe"] = call(lambda: durable("never", True))
    out["durable.unsafe"] = call(lambda: durable("never", False))

    # ---- the provider-stream adapter -----------------------------------------------------
    def adapted(items: list, coroutine: bool = False) -> Any:
        async def upstream() -> Any:
            for item in items:
                yield item

        async def opened() -> Any:
            return upstream()

        async def go() -> list:
            source = opened() if coroutine else upstream()
            return [[d.kind.value, d.content, d.is_block_end] async for d in q._as_provider_deltas(source)]

        return asyncio.run(go())

    d1 = ProviderDelta(kind=ProviderDeltaKind.text, content="a")
    d2 = ProviderDelta(kind=ProviderDeltaKind.thinking, content="t")
    ev = LLMStreamEvent(name="content_block_delta", payload={"text": "x"})
    stop = LLMStreamEvent(name="content_block_stop")
    out["deltas.deltas"] = call(lambda: adapted([d1, ev, d2]))
    out["deltas.events"] = call(lambda: adapted([ev, d1, stop, LLMStreamEvent(name="message_start")]))
    out["deltas.empty"] = call(lambda: adapted([]))
    out["deltas.none_first"] = call(lambda: adapted([None, d1]))
    out["deltas.unknown"] = call(lambda: adapted([3, d1]))
    out["deltas.coroutine"] = call(lambda: adapted([d1], coroutine=True))
    out["deltas.not_iterable"] = call(lambda: asyncio.run(_first(q._as_provider_deltas(5))))


async def _first(gen: Any) -> Any:
    async for item in gen:
        return item
    return None


if __name__ == "__main__":
    print(json.dumps(ask(), sort_keys=True, default=repr))
