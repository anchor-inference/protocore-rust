# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The parity matrix of the turn-policy classes: the questions asked of the pin and the wheel.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_policies_classes_parity.py`` runs it on the reference
interpreter and on the wheel and compares.

Every policy class of ``protocore.runtime.turn_policies.*`` is built with
recording callables and applied, at each of its coordinates, to a stand-in run
and a ``TurnContext`` in a range of states, with the callables answering in a
range of ways; a subclass that wraps ``apply`` is applied the same way. An
answer is everything a reader sees: the events in order, the calls the policy
made with their arguments, the turn's flags and outcome afterwards, the run's
state, and the exception that left ``apply``. The module-level helpers and
constants of the same modules are asked directly.
"""
from __future__ import annotations

import asyncio
import importlib
import json
import sys
import warnings
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

POLICIES = {
    "answer_floor": "AnswerFloorPolicy",
    "cancellation": "CancellationPolicy",
    "empty_completion": "EmptyCompletionGuardPolicy",
    "empty_model_turn": "EmptyModelTurnPolicy",
    "longfile": "LongFileConvergencePolicy",
    "output_cap": "OutputCapRecoveryPolicy",
    "provider_failure": "ProviderFailurePolicy",
    "repeat_guard": "StreamLoopGuardPolicy",
    "run_ceilings": "RunCeilingsPolicy",
    "terminal_tool_finish": "TerminalToolFinishPolicy",
    "truncated_tool_call": "TruncatedToolCallRecoveryPolicy",
}

#: The keyword arguments that are optional in the pin: given in one variant,
#: left out in another.
OPTIONAL = {"model_changed_event", "current_rung", "draw_retry"}


def norm(value: Any) -> Any:
    """A JSON form of a value a callable was handed or a policy left."""
    from protocore.contracts.types import Message, ToolCall
    from protocore.runtime.events import TurnEvent

    if value is None or isinstance(value, (bool, int, float, str)):
        if isinstance(value, float):
            return round(value, 6)
        return value
    if isinstance(value, Engine):
        return "<engine>"
    if isinstance(value, TurnEvent):
        return ["event", value.type.value, norm(dict(value.payload))]
    if isinstance(value, ToolCall):
        return ["call", value.id, value.name]
    if isinstance(value, Message):
        return ["message", value.role.value, len(value.content_blocks), norm(dict(value.metadata))]
    if isinstance(value, BaseException):
        return ["exc", type(value).__name__, str(value)]
    if isinstance(value, Wait):
        return ["wait", value.interrupt_id]
    if hasattr(value, "value") and type(value).__module__.startswith("protocore"):
        return norm(value.value)
    if isinstance(value, dict):
        return {str(k): norm(v) for k, v in sorted(value.items(), key=lambda kv: str(kv[0]))}
    if isinstance(value, (list, tuple)):
        return [norm(v) for v in value]
    if isinstance(value, (set, frozenset)):
        return sorted(str(norm(v)) for v in value)
    return ["obj", type(value).__name__]


class Wait:
    """What the host's ``park`` returns: a wait the run holds."""

    def __init__(self, n: int, call_id: str) -> None:
        self.interrupt_id = f"wait-{n}"
        self.tool_call_id = call_id
        self.tool_name = "Write"


class Engine:
    """The run as a policy sees it (``ITurnState``), recording what it is asked."""

    def __init__(self, log: list[Any], *, stop: bool, history: list[Any]) -> None:
        from protocore.contracts.runtime_constants import LoopConstants
        from protocore.runtime.loop_state import LoopState
        from protocore.runtime.usage import TokenUsage

        self._log = log
        self.history = history
        self.state = LoopState.RUNNING
        self.rc = LoopConstants()
        self.stop_requested = stop
        self.is_terminal = False
        self.total_usage = TokenUsage(input_tokens=7, output_tokens=3)
        self.compaction_backoff_left = 0
        self.compaction_backoff_prompt_tokens = 0

    def transition_to(self, state: Any) -> None:
        self._log.append(["engine.transition_to", norm(state)])
        self.state = state

    def turn_id(self) -> str:
        return "turn-1"

    def prompt_text(self, name: str, **context: Any) -> str:
        self._log.append(["engine.prompt_text", name, norm(context)])
        return f"<{name}>"

    async def persist_snapshot(self) -> None:
        self._log.append(["engine.persist_snapshot"])

    def forget_tool_name(self, call_id: str) -> None:
        self._log.append(["engine.forget_tool_name", call_id])

    def release_interrupt(self, interrupt_id: str) -> None:
        self._log.append(["engine.release_interrupt", interrupt_id])

    def needs_compaction(self) -> bool:
        return False

    def needs_emergency_compaction(self) -> bool:
        return False


#: Every event the host's callables made: a policy hands on the host's own object.
MADE: list[Any] = []


def event(by: str, **payload: Any) -> Any:
    from protocore.runtime.events import EventType, TurnEvent

    made = TurnEvent(type=EventType.STATE_CHANGED, run_id="run-probe", payload={"by": by, **payload})
    MADE.append(made)
    return made


def pending_event(call_id: str) -> Any:
    from protocore.runtime.events import EventType, TurnEvent

    return TurnEvent(type=EventType.TOOL_CALL_PENDING, run_id="run-probe", payload={"tool_call_id": call_id})


class Fakes:
    """The callables a policy is built with, answering as ``answer`` says."""

    def __init__(self, log: list[Any], answer: bool) -> None:
        self.log = log
        self.answer = answer
        self.counts: dict[str, int] = {}
        self.waits = 0

    def rec(self, name: str, *args: Any, **kwargs: Any) -> None:
        self.log.append([name, norm(list(args)), norm(kwargs)])

    def pred(self, name: str) -> Any:
        def f(*args: Any, **kwargs: Any) -> bool:
            self.rec(name, *args, **kwargs)
            if self.answer is None:
                raise ValueError(f"{name} failed")
            return self.answer
        return f

    def none(self, name: str) -> Any:
        def f(*args: Any, **kwargs: Any) -> None:
            self.rec(name, *args, **kwargs)
        return f

    def number(self, name: str, value: Any) -> Any:
        def f(*args: Any, **kwargs: Any) -> Any:
            self.rec(name, *args, **kwargs)
            return value
        return f

    def ev(self, name: str) -> Any:
        def f(*args: Any, **kwargs: Any) -> Any:
            self.rec(name, *args, **kwargs)
            return event(name)
        return f

    def maybe_ev(self, name: str) -> Any:
        def f(*args: Any, **kwargs: Any) -> Any:
            self.rec(name, *args, **kwargs)
            return event(name) if self.answer else None
        return f

    def admit(self, name: str) -> Any:
        def f(engine: Any, calls: Any) -> dict[str, str]:
            self.rec(name, engine, list(calls))
            if self.answer:
                return {call.id: "per_message" for call in list(calls)[1:]}
            return {}
        return f

    def evs(self, name: str) -> Any:
        def f(*args: Any, **kwargs: Any) -> list[Any]:
            self.rec(name, *args, **kwargs)
            return [event(name, n=1), event(name, n=2)]
        return f

    def source(self, name: str, *, pending: bool = False) -> Any:
        def f(*args: Any, **kwargs: Any) -> Any:
            self.rec(name, *args, **kwargs)

            async def gen() -> Any:
                yield event(name)
                if pending and self.answer:
                    call = args[1] if len(args) > 1 else None
                    yield pending_event(getattr(call, "id", "c"))
                    yield event(name, after="pending")
            return gen()
        return f

    def drive(self, name: str) -> Any:
        def f(*args: Any, **kwargs: Any) -> Any:
            self.rec(name, *args, **kwargs)

            async def gen() -> Any:
                yield event(name)
                yield self.answer is True
            return gen()
        return f

    def awaited(self, name: str, value: Any) -> Any:
        async def f(*args: Any, **kwargs: Any) -> Any:
            self.rec(name, *args, **kwargs)
            return value
        return f

    def counter(self, name: str) -> Any:
        from protocore.runtime.turn_policies import RunCounter

        start = 5 if self.answer is True else 0
        self.counts[name] = start

        def read(engine: Any) -> int:
            self.rec(f"{name}.read")
            return self.counts[name]

        def charge(engine: Any) -> int:
            self.rec(f"{name}.charge")
            self.counts[name] += 1
            return self.counts[name]

        def reset(engine: Any) -> None:
            self.rec(f"{name}.reset")
            self.counts[name] = 0

        return RunCounter(read=read, charge=charge, reset=reset)

    def park(self, name: str) -> Any:
        def f(engine: Any, call_id: str, **kwargs: Any) -> Any:
            self.rec(name, engine, call_id, **kwargs)
            self.waits += 1
            return Wait(self.waits, call_id)
        return f

    def salvage(self) -> Any:
        from protocore.runtime.turn_policies.output_cap import TruncationSalvage

        return TruncationSalvage(
            state_path=self.number("salvage.state_path", "/w/big.txt" if self.answer else None),
            partial_content=self.number("salvage.partial_content", "partial" if self.answer else ""),
            land_partial=self.source("salvage.land_partial"),
            recovery_text=self.number("salvage.recovery_text", "chunk it"),
            is_content_mutation=self.pred("salvage.is_content_mutation"),
            paths=self.number("salvage.paths", ["/w/big.txt"]),
            driver_enabled=self.pred("salvage.driver_enabled"),
            chunkable_names=self.number("salvage.chunkable_names", frozenset({"Write"})),
            note_truncated=self.none("salvage.note_truncated"),
            register_turn=self.none("salvage.register_turn"),
        )

    def block_identical(self, name: str) -> Any:
        def f(engine: Any, calls: Any, n: int) -> Any:
            self.rec(name, engine, list(calls), n)
            if self.answer:
                return list(calls)[:1], [event(name)]
            return list(calls), []
        return f

    def build(self, param: str) -> Any:
        f = self
        table: dict[str, Any] = {
            "advance_chain": lambda: f.awaited(param, "model-2"),
            "await_backoff": lambda: f.awaited(param, None),
            "backoff": lambda: f.number(param, 0.25),
            "block_identical": lambda: f.block_identical(param),
            "charge_pointer": lambda: f.number(param, 2),
            "commit_usage": lambda: f.maybe_ev(param),
            "context_overflow": lambda: f.source(param),
            "continue_prompt_event": lambda: f.ev(param),
            "current_rung": lambda: f.number(param, "model-1"),
            "dispatch": lambda: f.source(param, pending=True),
            "drive": lambda: f.drive(param),
            "enter_wind_down": lambda: f.evs(param),
            "wind_down": lambda: f.evs(param),
            "fallback_event": lambda: f.ev(param),
            "guard_event": lambda: f.ev(param),
            "log": lambda: f.none(param),
            "log_crash": lambda: f.none(param),
            "log_failure": lambda: f.none(param),
            "log_output_budget_exhausted": lambda: f.none(param),
            "message_stop": lambda: f.ev(param),
            "model_changed_event": lambda: f.ev(param),
            "park": lambda: f.park(param),
            "parked_event": lambda: f.ev(param),
            "pointer": lambda: f.number(param, ("/w/a.md", 10, 9000) if f.answer else None),
            "reasoning_cut_event": lambda: f.ev(param),
            "reasoning_cut_step": lambda: f.number(param, "low" if f.answer else None),
            "recovery_result_event": lambda: f.ev(param),
            "redrives_spent": lambda: f.number(param, 0),
            "retry_event": lambda: f.ev(param),
            "salvage": lambda: f.salvage(),
            "state_change": lambda: f.ev(param),
            "state_event": lambda: f.ev(param),
            "admit": lambda: f.admit(param),
            "wound_down": lambda: f.pred(param),
            "transition_event": lambda: f.ev(param),
            "wind_down_budget": lambda: f.number(param, 3),
            "wind_down_finalize": lambda: f.maybe_ev(param),
            "result_is_terminal": lambda: f.pred(param),
        }
        if param in table:
            return table[param]()
        if param in {"empty_rounds", "reasoning_cut_rounds", "post_tool_nudges", "nudges",
                     "recoveries", "retries"}:
            return f.counter(param)
        if param in {"teardown", "seal", "llm_terminal", "precondition_terminal", "empty_terminal",
                     "voluntary_completion", "preserved_finish"}:
            return f.source(param)
        if param.startswith(("append_", "release_", "spend_", "charge_", "pair_", "pin_",
                             "reasoning_cut_restore")):
            return f.none(param)
        return f.pred(param)


def params(cls: Any) -> list[str]:
    """The pin's keyword names of the class (read off the pin's own source)."""
    return SIGNATURES[cls.__name__]


SIGNATURES = {
    "AnswerFloorPolicy": ["applies", "pointer", "charge_pointer", "release_pointer",
                          "spend_short_answer_repair", "append_repair", "log", "state_change"],
    "CancellationPolicy": ["teardown"],
    "EmptyCompletionGuardPolicy": ["has_terminal_tool_result", "has_final_answer", "redrives_spent",
                                   "charge_redrive", "append_redrive_nudge", "empty_terminal",
                                   "voluntary_completion", "state_change"],
    "EmptyModelTurnPolicy": ["empty_rounds", "reasoning_cut_rounds", "post_tool_nudges",
                             "append_continue_prompt", "append_post_tool_nudge", "continue_prompt_event",
                             "reasoning_cut_step", "reasoning_cut_restore", "append_reasoning_cut_nudge",
                             "reasoning_cut_event", "enter_wind_down", "wind_down_budget", "llm_terminal",
                             "state_change", "forcing_terminal_call"],
    "LongFileConvergencePolicy": ["seal", "drive"],
    "OutputCapRecoveryPolicy": ["recoveries", "salvage", "dispatch", "admit", "wound_down",
                                "hold_message_calls", "release_message_calls", "park", "parked_event",
                                "result_is_terminal", "pair_orphans", "recovery_result_event", "wind_down",
                                "wind_down_budget", "pin_backstop", "llm_terminal", "state_event"],
    "ProviderFailurePolicy": ["advance_chain", "context_overflow", "has_preserved_answer",
                              "has_terminal_tool_result", "has_final_answer", "produced_output",
                              "preserved_finish", "wind_down", "wind_down_budget", "llm_terminal",
                              "fallback_event", "retry_event", "commit_usage", "backoff", "may_retry",
                              "await_backoff", "retries", "log_crash", "log_failure",
                              "model_changed_event", "current_rung", "draw_retry"],
    "StreamLoopGuardPolicy": ["nudges", "block_identical", "guard_event"],
    "RunCeilingsPolicy": ["tool_call_budget_reached", "deadline_reached", "has_terminal_tool_result",
                          "has_final_answer", "enter_wind_down", "wind_down_budget", "llm_terminal",
                          "precondition_exhausted", "precondition_terminal", "wind_down_armed",
                          "wind_down_finalize", "pair_orphans", "transition_event", "message_stop",
                          "log_output_budget_exhausted"],
    "TerminalToolFinishPolicy": ["pair_orphans"],
    "TruncatedToolCallRecoveryPolicy": ["recoveries", "llm_terminal", "dispatch", "admit",
                                        "carry_message_calls", "release_message_calls", "park",
                                        "parked_event", "result_is_terminal", "pair_orphans",
                                        "recovery_result_event"],
}


def calls(*specs: tuple[str, str, dict[str, Any], str]) -> list[Any]:
    """Tool calls ``(id, name, arguments, cut)``: ``cut`` names how the call was
    truncated - ``partial`` (partial arguments and a stop), ``cap`` (the output cap)."""
    from protocore.contracts.types import ToolCall

    return [ToolCall(id=i, name=n, arguments=a, args_partial_truncated=cut in {"partial", "cap"},
                     truncated_by_output_cap=cut == "cap") for i, n, a, cut in specs]


def errors() -> dict[str, Any]:
    from protocore.contracts.llm import (
        LLMContextWindowExceeded,
        LLMProviderError,
        LLMRateLimitError,
        LLMTimeoutError,
    )

    return {
        "none": None,
        "provider": LLMProviderError("upstream broke"),
        "rate": LLMRateLimitError("slow down"),
        "timeout": LLMTimeoutError("took too long"),
        "window": LLMContextWindowExceeded("too big"),
        "crash": RuntimeError("a bug"),
    }


def turns() -> dict[str, dict[str, Any]]:
    whole = calls(("c1", "Write", {"path": "/w/a", "content": "x"}, ""))
    cut = calls(("c1", "Write", {"path": "/w/big.txt", "content": "par"}, "cap"),
                ("c2", "Read", {"path": "/w/b"}, ""))
    partial = calls(("c1", "Write", {"path": "/w/c"}, "partial"),
                    ("c2", "Read", {"path": "/w/b"}, ""))
    return {
        "plain": {},
        "text": {"text_emitted": True, "finish_reason": "stop", "turn_budget": 4},
        "length": {"finish_reason": "length", "reasoning_emitted": True, "reasoning_chars": 900},
        "empty_length": {"finish_reason": "length"},
        "tools": {"tool_calls_pending": True, "pending_tool_calls": whole, "finish_reason": "tool_calls",
                  "tool_results_ready": True, "dispatched_tools": True},
        "cut_tools": {"tool_calls_pending": True, "pending_tool_calls": cut, "finish_reason": "length"},
        "partial_tools": {"tool_calls_pending": True, "pending_tool_calls": partial,
                          "finish_reason": "stop"},
        "terminal": {"terminal_tool_finished": True, "text_emitted": True, "turn_budget": 0},
    }


def history() -> list[Any]:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return [
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="do it")]),
        Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="done")]),
    ]


async def apply_once(policy: Any, engine: Engine, coordinate: Any, turn_kw: dict[str, Any],
                     error: Any, kind: str) -> dict[str, Any]:
    from dataclasses import asdict

    from protocore.contracts.turn_policy import TurnContext, TurnFlags

    kw = dict(turn_kw)
    if error is not None:
        kw["stream_error"] = error
        kw["stored_stream_error"] = (error, kind)
    turn = TurnContext(engine=engine, flags=TurnFlags(assistant_message_idx=1), coordinate=coordinate, **kw)
    events: list[Any] = []
    raised = None
    own: list[bool] = []
    try:
        async for evt in policy.apply(turn):
            events.append(norm(evt))
            own.append(any(evt is made for made in MADE))
    except BaseException as exc:  # noqa: BLE001 - the answer is what left
        raised = [type(exc).__name__, str(exc)]
    outcome = turn.outcome
    stored = turn.stored_stream_error
    return {
        "events": events,
        "own": own,
        "raised": raised,
        "flags": norm(asdict(turn.flags)),
        "outcome": norm({
            "directive": outcome.directive, "extra_turn": outcome.extra_turn,
            "turn_budget": outcome.turn_budget, "rebuild_context": outcome.rebuild_context,
            "reason": outcome.reason, "tool_calls": outcome.tool_calls,
        }),
        "stored": None if stored is None else [type(stored[0]).__name__, stored[1]],
        "state": norm(engine.state),
        "history": len(engine.history),
    }


def policy_cases(out: dict[str, Any]) -> None:
    from protocore.runtime.turn_policies import TurnPolicyRegistry  # noqa: F401 - imports the package

    errs = errors()
    for module, name in POLICIES.items():
        cls = getattr(importlib.import_module(f"protocore.runtime.turn_policies.{module}"), name)
        out[f"{name}.name"] = cls.name
        out[f"{name}.coordinates"] = norm(cls.coordinates)
        subclass = type(f"Sub{name}", (cls,), {"apply": _wrapped_apply})
        for coordinate in sorted(cls.coordinates, key=lambda c: c.value):
            for turn_name, turn_kw in turns().items():
                for answer in (False, True, None):
                    for err_name in (["none", "provider", "rate", "timeout", "window", "crash"]
                                     if module in {"provider_failure", "run_ceilings"} else ["none"]):
                        for stop in (False, True):
                            for make in (cls, subclass):
                                if make is subclass and (stop or err_name != "none"):
                                    continue
                                if answer is None and (stop or err_name not in {"none", "provider"}):
                                    continue
                                log: list[Any] = []
                                fakes = Fakes(log, answer)
                                MADE.clear()
                                kwargs = {p: fakes.build(p) for p in params(cls)
                                          if not (p in OPTIONAL and not answer)}
                                policy = make(**kwargs)
                                engine = Engine(log, stop=stop, history=history())
                                answer_ = asyncio.run(apply_once(policy, engine, coordinate, turn_kw,
                                                                 errs[err_name], "stream_error"))
                                answer_["log"] = log
                                key = (f"{name}{'.sub' if make is subclass else ''}.{coordinate.value}."
                                       f"{turn_name}.{answer}.{err_name}.{stop}")
                                out[key] = answer_
        # the constructor's argument errors
        for label, args, kwargs in [("positional", (1,), {}), ("missing", (), {}),
                                    ("unknown", (), {"nope": 1})]:
            try:
                cls(*args, **kwargs)
                out[f"{name}.init.{label}"] = "built"
            except TypeError as exc:
                out[f"{name}.init.{label}"] = ["TypeError", _short(str(exc))]


def _short(text: str) -> str:
    # the qualified name a native class reports vs the pin's short one; the
    # "keyword-only"/"positional" wording of PyO3 vs CPython is compared by the arguments named
    import re

    names = re.findall(r"'([a-z_]+)'", text)
    return " ".join(sorted(set(names)))


async def _wrapped_apply(self: Any, turn: Any) -> Any:
    from protocore.runtime.events import EventType, TurnEvent

    yield TurnEvent(type=EventType.STATE_CHANGED, run_id="run-probe", payload={"by": "subclass.before"})
    async for evt in super(type(self), self).apply(turn):
        yield evt
    yield TurnEvent(type=EventType.STATE_CHANGED, run_id="run-probe", payload={"by": "subclass.after"})


def leaf_cases(out: dict[str, Any]) -> None:
    from protocore.contracts.llm import LLMProviderError, ProviderFailure, ProviderFailureReason
    from protocore.contracts.types import (
        SYNTHETIC_RECOVERY_METADATA_KEY,
        SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
        Message,
        MessageRole,
        TextBlock,
    )
    from protocore.runtime.turn_policies import output_cap, provider_failure, sibling_walk, truncated_tool_call

    out["RESUME_PROMPT"] = output_cap.RESUME_PROMPT
    out["_CHARS_PER_LINE"] = truncated_tool_call._CHARS_PER_LINE
    out["_ESTIMATE_TARGET_BYTES"] = truncated_tool_call._ESTIMATE_TARGET_BYTES
    salvage_cls = output_cap.TruncationSalvage
    import dataclasses

    out["TruncationSalvage.fields"] = [f.name for f in dataclasses.fields(salvage_cls)]
    one = salvage_cls(*range(10))
    out["TruncationSalvage.repr"] = repr(one)
    out["TruncationSalvage.eq"] = one == salvage_cls(*range(10))
    try:
        one.paths = 3  # type: ignore[misc]
        out["TruncationSalvage.frozen"] = "assigned"
    except Exception as exc:  # noqa: BLE001
        out["TruncationSalvage.frozen"] = type(exc).__name__

    class Duck:
        def __init__(self, **kw: Any) -> None:
            self.__dict__.update(kw)

    probes = {
        "plain": RuntimeError("x"),
        "provider": LLMProviderError("x"),
        "not_retryable": LLMProviderError("x", retryable=False),
    }
    for reason in ProviderFailureReason:
        verdict = ProviderFailure(reason=reason, retryable=reason.value == "rate_limit")
        exc = LLMProviderError("x")
        exc.classified = verdict
        probes[f"verdict.{reason.value}"] = exc
        duck = LLMProviderError("x")
        duck.classified = Duck(reason=reason.value)
        probes[f"duck.{reason.value}"] = duck
    flagged = LLMProviderError("x")
    flagged.classified = Duck(reason="billing", retryable=True)
    probes["duck.flag"] = flagged
    odd = LLMProviderError("x")
    odd.classified = Duck(reason=429, retryable="yes")
    probes["duck.odd"] = odd
    for label, exc in probes.items():
        for fn in ("_classified_reason", "_says_retryable", "_wind_down_may_help"):
            try:
                out[f"{fn}.{label}"] = getattr(provider_failure, fn)(exc)
            except Exception as error:  # noqa: BLE001
                out[f"{fn}.{label}"] = ["raised", type(error).__name__]

    def gate(meta: dict[str, Any], role: Any = MessageRole.user) -> Message:
        return Message(role=role, content_blocks=[TextBlock(text="t")], metadata=meta)

    for label, hist in {
        "empty": [],
        "repair": [gate({SYNTHETIC_RECOVERY_METADATA_KEY: SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR})],
        "other": [gate({SYNTHETIC_RECOVERY_METADATA_KEY: "other"})],
        "assistant": [gate({SYNTHETIC_RECOVERY_METADATA_KEY: SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR},
                           MessageRole.assistant)],
        "earlier": [gate({SYNTHETIC_RECOVERY_METADATA_KEY: SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR}),
                    gate({})],
    }.items():
        out[f"prose_gate_just_injected.{label}"] = sibling_walk.prose_gate_just_injected(Duck(history=hist))

    for answer in (False, True):
        for label in ("dispatch_parking_holds", "park_deferred_hold"):
            for with_pending in (False, True):
                log: list[Any] = []
                fakes = Fakes(log, answer)
                engine = Engine(log, stop=False, history=history())
                parked: list[Any] = []
                call = calls(("c9", "Write", {}, ""))[0]

                async def run() -> list[Any]:
                    if label == "dispatch_parking_holds":
                        gen = sibling_walk.dispatch_parking_holds(
                            engine, call, dispatch=fakes.source("dispatch", pending=with_pending),
                            park=fakes.park("park"), parked=parked)
                    else:
                        evs = [event("a"), pending_event("c9"), event("b"), pending_event("c9")]
                        gen = sibling_walk.park_deferred_hold(
                            engine, "c9", evs if with_pending else evs[::2],
                            park=fakes.park("park"), parked=parked)
                    return [norm(e) async for e in gen]

                got = asyncio.run(run())
                out[f"{label}.{answer}.{with_pending}"] = {
                    "events": got, "log": log, "parked": norm(parked),
                    "same": [p is q for p, q in zip(parked, parked)],
                }


def strategy_cases(out: dict[str, Any]) -> None:
    from protocore.contracts.llm import LLMStreamEvent, ProviderDelta
    from protocore.runtime import loop_strategies as ls

    out["_logger"] = ls._logger.name

    class Ctx:
        def __init__(self, budgets: Any) -> None:
            self.budgets = budgets

    class Budgets:
        max_context = 10_000

    class Eng:
        class config:  # noqa: N801
            from protocore.contracts.runtime_constants import LoopConstants
            rc = LoopConstants(model_context_window=50_000, llm_output_max_tokens_ratio=0.25)

    out["_plan_max_tokens.budgets"] = ls._plan_max_tokens(Eng(), Ctx(Budgets()))
    out["_plan_max_tokens.none"] = ls._plan_max_tokens(Eng(), Ctx(None))

    def deltas() -> list[Any]:
        from protocore.contracts.llm import ProviderDeltaKind as K

        return [ProviderDelta(kind=K.text, content="a"), "junk", ProviderDelta(kind=K.text, content="b"),
                ProviderDelta(kind=K.finish, finish_reason="stop")]

    def events_() -> list[Any]:
        return [
            LLMStreamEvent(name="message_start", payload={}),
            LLMStreamEvent(name="content_block_delta", payload={"index": 0, "kind": "text", "text": "a"}),
            "junk",
            LLMStreamEvent(name="content_block_delta", payload={"index": 0, "kind": "text", "text": "b"}),
            LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"}),
        ]

    async def agen(items: list[Any]) -> Any:
        for item in items:
            yield item

    async def coro(items: list[Any]) -> Any:
        return agen(items)

    async def collect(upstream: Any) -> Any:
        try:
            return [repr(d) for d in [x async for x in ls._normalised_deltas(upstream)]]
        except Exception as exc:  # noqa: BLE001
            return ["raised", type(exc).__name__]

    for label, make in {
        "deltas": lambda: agen(deltas()),
        "deltas.coroutine": lambda: coro(deltas()),
        "events": lambda: agen(events_()),
        "empty": lambda: agen([]),
        "unknown": lambda: agen(["junk", "more"]),
        "not_iterable": lambda: 5,
    }.items():
        out[f"_normalised_deltas.{label}"] = asyncio.run(collect(make()))


def _scenario_factory(tree: str | None) -> Any:
    """The pin's scenario harness (``tests/scenarios/conftest.py``), over
    whichever ``protocore`` this process imports."""
    import importlib.util
    from pathlib import Path

    root = Path(tree) if tree else Path(__file__).resolve().parents[3] / "export" / "pinned" / _pin()
    if str(root) not in sys.path:
        sys.path.append(str(root))
    spec = importlib.util.spec_from_file_location("_policy_scenarios", root / "tests" / "scenarios" / "conftest.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules["_policy_scenarios"] = module
    assert spec.loader is not None
    spec.loader.exec_module(module)
    fixture = module.scenario
    for attr in ("_get_wrapped_function", "__wrapped__"):
        inner = getattr(fixture, attr, None)
        if inner is not None:
            fixture = inner() if attr == "_get_wrapped_function" else inner
            break
    return fixture(), module


def _pin() -> str:
    from pathlib import Path

    root = Path(__file__).resolve().parents[3]
    fields = dict(line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
                  if "=" in line and not line.startswith("#"))
    return fields["commit"].strip()


def engine_cases(out: dict[str, Any], tree: str | None) -> None:
    """Policies of these classes in a host's own set, driven by a real turn."""
    from protocore.runtime.turn_policies import TurnPolicyRegistry
    from protocore.runtime.turn_policies.answer_floor import AnswerFloorPolicy
    from protocore.runtime.turn_policies.empty_completion import EmptyCompletionGuardPolicy
    from protocore.runtime.turn_policies.terminal_tool_finish import TerminalToolFinishPolicy

    build, module = _scenario_factory(tree)

    def once(fakes: Fakes, name: str) -> Any:
        state = {"n": 0}

        def f(*args: Any, **kwargs: Any) -> bool:
            fakes.rec(name, *args, **kwargs)
            state["n"] += 1
            return state["n"] == 1
        return f

    def answer_floor(fakes: Fakes) -> Any:
        kwargs = {p: fakes.build(p) for p in SIGNATURES["AnswerFloorPolicy"]}
        kwargs["applies"] = once(fakes, "applies")
        kwargs["pointer"] = fakes.number("pointer", None)

        def append_repair(engine: Any) -> None:
            from protocore.contracts.types import Message, MessageRole, TextBlock

            fakes.rec("append_repair", engine)
            engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="say it")]))
        kwargs["append_repair"] = append_repair
        return AnswerFloorPolicy(**kwargs)

    class LoggedFloor(AnswerFloorPolicy):
        async def apply(self, turn: Any) -> Any:  # type: ignore[override]
            yield event("subclass", coordinate=turn.coordinate.value)
            async for evt in super().apply(turn):
                yield evt

    def logged_floor(fakes: Fakes) -> Any:
        made = answer_floor(fakes)
        return LoggedFloor(**{p: getattr(made, "_" + p) for p in SIGNATURES["AnswerFloorPolicy"]})

    def guard(fakes: Fakes) -> Any:
        kwargs = {p: fakes.build(p) for p in SIGNATURES["EmptyCompletionGuardPolicy"]}
        kwargs["has_final_answer"] = fakes.number("has_final_answer", True)
        kwargs["has_terminal_tool_result"] = fakes.number("has_terminal_tool_result", False)
        return EmptyCompletionGuardPolicy(**kwargs)

    def finish(fakes: Fakes) -> Any:
        return TerminalToolFinishPolicy(pair_orphans=fakes.none("pair_orphans"))

    for label, make, responses in [
        ("answer_floor", answer_floor, ["short", "the fuller answer to the question"]),
        ("answer_floor.subclass", logged_floor, ["short", "the fuller answer to the question"]),
        ("empty_completion", guard, ["an answer"]),
        ("terminal_tool_finish", finish, ["an answer"]),
    ]:
        log: list[Any] = []
        fakes = Fakes(log, True)
        policy = make(fakes)
        run = build(turn_policies=TurnPolicyRegistry([policy]))
        for text in responses:
            run.llm.queue_response(text=text)
        try:
            events = asyncio.run(run.run("do the thing"))
            raised = None
        except BaseException as exc:  # noqa: BLE001
            events, raised = [], [type(exc).__name__, str(exc)]
        out[f"engine.{label}"] = {
            "events": [e.type.value for e in events],
            "reasons": [str(e.payload.get("reason", "")) for e in events if e.type.value == "state_changed"],
            "by": [e.payload["by"] for e in events if "by" in e.payload],
            "log": [entry[0] for entry in log],
            "requests": len(run.llm.requests) if hasattr(run.llm, "requests") else None,
            "raised": raised,
            "state": norm(run.engine.state),
        }


def main() -> None:
    out: dict[str, Any] = {}
    engine_cases(out, sys.argv[1] if len(sys.argv) > 1 else None)
    leaf_cases(out)
    strategy_cases(out)
    policy_cases(out)
    json.dump(out, sys.stdout, sort_keys=True, default=str)


if __name__ == "__main__":
    main()
