#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden scenarios of the lifecycle registry (``protocore.hooks.HookManager``).

Run with an interpreter of the gate's lock and the pinned checkout first on
``sys.path``; prints one JSON object per line, which
``export/gate/golden/hooks.jsonl`` holds and
``crates/protocore/tests/hooks_manager_golden.rs`` replays on the crate with
native handlers that follow the same scripts:

    PYTHONHASHSEED=0 target/gate/venv-reference/bin/python -P \\
        export/gate/golden_cases/hooks.py <pinned tree> > export/gate/golden/hooks.jsonl

A line is ``{"case", "op", "context", "registrations", "work", "trace",
"result"}``. ``op`` is ``dispatch`` or ``around``. A registration is
``{"point", "kind", "owner", "priority", "scope", "timeout_s", "script"}``;
its script is a list of steps the handler takes in order:

* ``["record"]`` - append ``owner:<payload as JSON>`` to the trace;
* ``["sleep", s]`` - ``await asyncio.sleep(s)``;
* ``["next"]`` / ``["next", payload]`` - (around) ``await next_(ctx)`` or
  with the context's payload replaced; the trace gets ``owner:next->`` and
  the verdict, or ``owner:next!`` and the class of what it raised, which
  propagates unless the next step is ``["swallow"]``;
* ``["return", value]`` - the answer: ``null``, ``{"decision": {...}}``,
  ``{"verdict": v}``, ``{"str": s}``, ``{"map": {...}}``, ``{"int": n}``;
* ``["raise", class]`` - ``RuntimeError``, ``ValueError``, ``KeyboardInterrupt``,
  ``CancelledError``.

``work`` is the script of the wrapped work (``around``). ``result`` is the
outcome (``model_dump(mode="json")``) or ``{"raised": class}``; ``trace`` what
the handlers recorded. Cases: priority and registration order, scope, every
kind's failure policy, unreadable answers, verdicts bare and as strings, the
transform chain, timeouts, cancellation (never a verdict), the around chain:
order, short circuit, ``next`` awaited twice, a payload passed down, a
handler outside or inside an inner denial, a failing work.
"""
from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/hooks.py", "hooks.jsonl", ["{tree}"]))

sys.path.insert(0, sys.argv[1])

from protocore.contracts.middleware import (  # noqa: E402
    LifecycleContext,
    LifecycleDecision,
    LifecycleScope,
    LifecycleVerdict,
    RegistrationKind,
)
from protocore.contracts.types import HookEvent  # noqa: E402
from protocore.hooks import HookManager  # noqa: E402

ERRORS = {
    "RuntimeError": RuntimeError,
    "ValueError": ValueError,
    "KeyboardInterrupt": KeyboardInterrupt,
    "CancelledError": asyncio.CancelledError,
}


def _value(spec):
    if spec is None:
        return None
    (tag, body), = spec.items()
    if tag == "decision":
        return LifecycleDecision(**body)
    if tag == "verdict":
        return LifecycleVerdict(body)
    if tag in ("str", "int"):
        return body
    if tag == "map":
        return dict(body)
    raise ValueError(tag)


def _handler(owner: str, script: list, trace: list, around: bool):
    async def run(ctx, next_=None):
        i = 0
        while i < len(script):
            step = script[i]
            i += 1
            if step[0] == "record":
                trace.append(f"{owner}:{json.dumps(ctx.payload, sort_keys=True)}")
            elif step[0] == "sleep":
                await asyncio.sleep(step[1])
            elif step[0] == "next":
                passed = ctx if len(step) == 1 else ctx.with_payload(step[1])
                try:
                    out = await next_(passed)
                    trace.append(f"{owner}:next->{out.verdict.value}")
                except BaseException as exc:  # noqa: BLE001
                    trace.append(f"{owner}:next!{type(exc).__name__}")
                    if i < len(script) and script[i][0] == "swallow":
                        i += 1
                        continue
                    raise
            elif step[0] == "return":
                return _value(step[1])
            elif step[0] == "raise":
                raise ERRORS[step[1]]("boom")
        return None

    if around:
        return lambda ctx, next_: run(ctx, next_)
    return lambda ctx: run(ctx)


async def _play(case: dict) -> dict:
    manager = HookManager()
    trace: list[str] = []
    for reg in case["registrations"]:
        kind = RegistrationKind(reg["kind"])
        manager.register(
            HookEvent(reg["point"]),
            kind,
            _handler(reg["owner"], reg["script"], trace, kind is RegistrationKind.around),
            owner=reg["owner"],
            scope=LifecycleScope(**reg["scope"]) if reg.get("scope") is not None else None,
            priority=reg.get("priority", 100),
            timeout_s=reg.get("timeout_s"),
        )
    ctx = LifecycleContext(**case["context"])
    try:
        if case["op"] == "dispatch":
            outcome = await manager.dispatch(ctx)
        else:
            work = _handler("work", case["work"], trace, False)
            outcome = await manager.around(ctx, work)
        result = outcome.model_dump(mode="json")
    except BaseException as exc:  # noqa: BLE001
        result = {"raised": type(exc).__name__}
    return {**case, "trace": trace, "result": result}


CTX = {"point": "pre_tool_use", "run_id": "run-1", "session_id": "sess-1", "tenant_id": "tenant-1",
       "payload": {"tool_name": "Read", "n": 1}}


def reg(owner, kind="decide", script=(("return", None),), **extra):
    return {"point": "pre_tool_use", "kind": kind, "owner": owner, "script": [list(s) for s in script], **extra}


DENY = {"decision": {"verdict": "deny", "reason": "no"}}
CASES = [
    ("empty", "dispatch", []),
    ("order", "dispatch", [reg("c", "observe", [["record"]], priority=50), reg("a", "observe", [["record"]], priority=10),
                           reg("b", "observe", [["record"]], priority=10)]),
    ("kinds_in_order", "dispatch", [reg("n", "notify", [["record"]]), reg("t", "transform", [["record"], ["return", None]]),
                                    reg("d", "decide", [["record"]]), reg("o", "observe", [["record"]])]),
    ("decide_denies_and_stops", "dispatch", [reg("p", "decide", [["return", DENY]]),
                                             reg("q", "decide", [["record"]], priority=200)]),
    ("decide_raises", "dispatch", [reg("j", "decide", [["raise", "RuntimeError"]])]),
    ("decide_base_exception", "dispatch", [reg("j", "decide", [["raise", "KeyboardInterrupt"]])]),
    ("decide_times_out", "dispatch", [reg("slow", "decide", [["sleep", 5], ["return", None]], timeout_s=0.01)]),
    ("decide_in_time", "dispatch", [reg("quick", "decide", [["sleep", 0.001], ["return", {"verdict": "fail_run"}]],
                                        timeout_s=5)]),
    ("decide_zero_timeout", "dispatch", [reg("z", "decide", [["return", None]], timeout_s=0)]),
    ("decide_nonsense", "dispatch", [reg("x", "decide", [["return", {"int": 17}]])]),
    ("decide_mapping_is_nonsense", "dispatch", [reg("x", "decide", [["return", {"map": {"a": 1}}]])]),
    ("decide_bad_string", "dispatch", [reg("x", "decide", [["return", {"str": "maybe"}]])]),
    ("verdict_string", "dispatch", [reg("a", "decide", [["return", {"str": "require_approval"}]])]),
    ("verdict_bare", "dispatch", [reg("a", "decide", [["return", {"verdict": "fail_run"}]])]),
    ("decision_with_replacement", "dispatch",
     [reg("a", "decide", [["return", {"decision": {"verdict": "require_approval", "reason": "ask",
                                                    "approval_token": "tok", "replacement": {"z": 2}}}]])]),
    ("allow_decision_replacement_ignored", "dispatch",
     [reg("a", "decide", [["return", {"decision": {"replacement": {"z": 2}}}]]), reg("b", "observe", [["record"]])]),
    ("observe_raises", "dispatch", [reg("audit", "observe", [["raise", "RuntimeError"]]), reg("d", "decide", [["record"]])]),
    ("notify_raises", "dispatch", [reg("hook", "notify", [["raise", "ValueError"]]), reg("o", "observe", [["record"]])]),
    ("observe_cancelled", "dispatch", [reg("o", "observe", [["raise", "CancelledError"]])]),
    ("decide_cancelled", "dispatch", [reg("o", "decide", [["raise", "CancelledError"]])]),
    ("transform_chain", "dispatch", [reg("r", "transform", [["return", {"map": {"sections": ["redacted"]}}]]),
                                     reg("w", "transform", [["record"], ["return", None]], priority=200),
                                     reg("d", "decide", [["record"]], priority=300)]),
    ("transform_decision", "dispatch", [reg("r", "transform", [["return", {"decision": {"replacement": {"k": "v"}}}]]),
                                        reg("n", "notify", [["record"]])]),
    ("transform_raises", "dispatch", [reg("r", "transform", [["raise", "ValueError"]])]),
    ("failures_accumulate", "dispatch", [reg("o1", "observe", [["raise", "RuntimeError"]]),
                                         reg("o2", "observe", [["raise", "ValueError"]]),
                                         reg("d", "decide", [["return", {"int": 1}]])]),
    ("scope_miss", "dispatch", [reg("s", "observe", [["record"]], scope={"run_id": "run-other"})]),
    ("scope_hit", "dispatch", [reg("s", "observe", [["record"]], scope={"tenant_id": "tenant-1", "run_id": "run-1"})]),
    ("other_point", "dispatch", [{**reg("x", "observe", [["record"]]), "point": "post_tool_use"}]),
    ("around_ignored_by_dispatch", "dispatch", [reg("g", "around", [["return", DENY]])]),
    ("around_empty", "around", []),
    ("around_short_circuit", "around", [reg("g", "around", [["return", DENY]])]),
    ("around_pass_through", "around", [reg("t", "around", [["record"], ["next"], ["return", {"decision": {}}]])]),
    ("around_order", "around", [reg("outer", "around", [["record"], ["next"], ["return", None]], priority=10),
                                reg("inner", "around", [["record"], ["next"], ["return", None]], priority=20)]),
    ("around_skip_without_deciding", "around", [reg("s", "around", [["return", None]])]),
    ("around_next_twice", "around", [reg("t", "around", [["next"], ["next", {"second": True}], ["return", None]]),
                                     reg("i", "around", [["record"], ["next"], ["return", None]], priority=200)]),
    ("around_payload_down", "around", [reg("t", "around", [["next", {"rewritten": 1}], ["return", None]])]),
    ("around_replacement", "around", [reg("t", "around", [["next"], ["return", {"decision": {"replacement": {"r": 1}}}]])]),
    ("around_inner_denies_outer_allows", "around", [reg("o", "around", [["next"], ["return", {"decision": {}}]], priority=1),
                                                    reg("i", "around", [["return", DENY]], priority=2)]),
    ("around_inner_denies_outer_denies", "around", [reg("o", "around", [["next"], ["return", DENY]], priority=1),
                                                    reg("i", "around", [["return", {"verdict": "require_approval"}]],
                                                        priority=2)]),
    ("around_raises", "around", [reg("w", "around", [["raise", "RuntimeError"]])]),
    ("around_raises_after_next", "around", [reg("w", "around", [["next"], ["raise", "RuntimeError"]]),
                                            reg("i", "around", [["raise", "ValueError"]], priority=200)]),
    ("around_unreadable", "around", [reg("u", "around", [["next"], ["return", {"int": 3}]])]),
    ("around_string_verdict", "around", [reg("u", "around", [["next"], ["return", {"str": "fail_run"}]])]),
    ("around_mapping_unreadable", "around", [reg("u", "around", [["next"], ["return", {"map": {"a": 1}}]])]),
    ("around_times_out", "around", [reg("slow", "around", [["sleep", 5], ["next"], ["return", None]], timeout_s=0.01)]),
    ("around_cancelled", "around", [reg("c", "around", [["raise", "CancelledError"]])]),
    ("around_work_raises", "around", [reg("t", "around", [["next"], ["return", None]])], [["raise", "RuntimeError"]]),
    ("around_work_raises_swallowed", "around", [reg("t", "around", [["next"], ["swallow"], ["return", None]])],
     [["raise", "RuntimeError"]]),
    ("around_work_cancelled", "around", [reg("t", "around", [["next"], ["return", None]])], [["raise", "CancelledError"]]),
    ("around_work_cancelled_swallowed", "around", [reg("t", "around", [["next"], ["swallow"], ["return", {"decision": {}}]])],
     [["raise", "CancelledError"]]),
    ("around_empty_work_raises", "around", [], [["raise", "ValueError"]]),
    ("around_empty_work_cancelled", "around", [], [["raise", "CancelledError"]]),
    ("around_scope_miss", "around", [reg("g", "around", [["return", DENY]], scope={"session_id": "other"})]),
    ("around_inner_failure_kept", "around", [reg("o", "around", [["next"], ["return", None]], priority=1),
                                             reg("i", "around", [["raise", "RuntimeError"]], priority=2)]),
]


def main() -> None:
    for name, op, registrations, *work in CASES:
        case = {"case": name, "op": op, "context": CTX, "registrations": registrations,
                "work": work[0] if work else [["record"]]}
        line = asyncio.run(_play(case))
        sys.stdout.write(json.dumps(line, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
