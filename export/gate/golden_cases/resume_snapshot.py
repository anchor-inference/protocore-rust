#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of ``QueryEngine.snapshot()``, read off the pin.

Run with the interpreter of the pinned upstream package, the pinned checkout on
``sys.path``; it writes ``export/gate/golden/resume_snapshot.jsonl``, which
``crates/protocore/tests/resume_snapshot_golden.rs`` replays on the crate:

    <pinned python> export/gate/golden_cases/resume_snapshot.py --out FILE
    python3 export/gate/golden_cases/resume_snapshot.py --check   # the gate

One JSON object per line. Each case builds an engine on the in-memory
adapters from ``config`` (the fields that differ from the defaults) and
``rc`` (the constants that differ), sets ``history`` when given, applies
``actions`` in order and records ``engine.snapshot()``:

- ``admit``: ``run(message)`` up to its first await - the state the turn-start
  ``_persist_snapshot`` sees (the message is ``message``);
- ``stop``: ``engine.stop()`` outside a drive;
- ``rearm``: ``engine.rearm()`` after a terminal run;
- ``turn``: a whole text turn (``reply`` queued on the provider, or the
  ``script`` of stream events, or - with ``provider_raises`` - a provider
  whose stream raises ``RuntimeError`` with that message, so the run ends
  failed and the snapshot carries its cause);
- ``reserve``: the intents of a batch, recorded and not yet in flight
  (``commit_intent(..., state=RESERVED)`` for each ``[tool, call id,
  arguments]`` of ``reserve``, put on ``engine.open_intents``);
- ``set``: the engine fields of ``set`` written as they are
  (``terminal_candidate``, ``terminal_candidate_reveto_used``,
  ``pre_dispatch_terminal_verify_used``, ``live_thinking_enabled``).

``tools`` names the tools registered before the actions: ``Sandbox`` is a
tool of the ``sandbox`` side-effect class, which the shell safety policy
sends for approval when no command spelling is declared.

The ids the core mints at random (an interrupt's ``interrupt_id``, an
intent's ``operation_id`` and ``reserved_result_ids``) are written as zeros
of the same shape; the replay masks them the same way.

The clocks are fixed (``clock``) and every message carries its own
``created_at``, so the file does not depend on the date; the rules mark is
derived under a fixed key.
"""
from __future__ import annotations

import sys

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/resume_snapshot.py", "resume_snapshot.jsonl",
                           ["--out", "{out}"], to_file=True))

import argparse
import asyncio
import json
import types
from pathlib import Path
from typing import Any

import protocore.runtime.query_engine as qe_module
from protocore.contracts.evidence import VerificationDelivery
from protocore.contracts.llm import LLMStreamEvent
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import Message, ToolDefinition, ToolParameterSchema, ToolResult
from protocore.runtime.intent import RESERVED, commit_intent
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

OUT = Path(__file__).resolve().parents[1] / "golden" / "resume_snapshot.jsonl"
MARK_KEY = "golden-rules-mark-key"
CREATED = "2026-01-02T03:04:05.123456Z"
CLOCK = {"monotonic": 1000.25, "time": 1767323045.5, "later": 1003.75}


def _msg(role: str, *blocks: dict[str, Any], **extra: Any) -> dict[str, Any]:
    return {"role": role, "content_blocks": list(blocks), "created_at": CREATED, **extra}


def _text(text: str) -> dict[str, Any]:
    return {"kind": "text", "text": text}


def _long_history(n: int) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    for i in range(n):
        k = i % 5
        if k == 0:
            out.append(_msg("user", _text(f"question {i}: ünïcode ✓ \"quoted\"")))
        elif k == 1:
            out.append(_msg("assistant", _text(f"let me look {i}"),
                            {"kind": "tool_use", "tool_call_id": f"toolu_{i:04d}", "name": "Read",
                             "arguments_json": json.dumps({"path": f"/w/f{i}.txt", "limit": i})}))
        elif k == 2:
            out.append(_msg("user", {"kind": "tool_result", "tool_call_id": f"toolu_{i - 1:04d}",
                                     "content": f"line {i}\n" * 3, "is_error": i % 2 == 0}))
        elif k == 3:
            out.append(_msg("assistant", {"kind": "thinking", "text": f"hmm {i}"},
                            _text(f"answer {i}"), reasoning_content=f"r{i}"))
        else:
            out.append(_msg("user", _text(f"follow-up {i}"), metadata={"k": i, "nested": {"a": [1, 2.5]}}))
    return out


CASES: list[dict[str, Any]] = [
    {"name": "fresh"},
    {"name": "fresh_child", "config": {
        "run_id": "child-1", "root_run_id": "root-1", "parent_run_id": "parent-1",
        "subagent_id": "sub-1", "run_depth": 1, "verification_delivery": "optimistic",
        "trimmed_tool_result_ids": ["t-b", "t-a", "t-b"], "tool_rules_session_id": "sess-x",
        "model_name": "other-model", "session_id": "s-2", "tenant_id": "tenant-2"},
     "rc": {"token_estimate_calibration": 1.25, "max_subagent_runs_per_tree": 3,
            "max_total_tokens_per_tree": 0}},
    {"name": "fresh_gated", "config": {"verification_delivery": "gated"}},
    {"name": "admitted", "actions": ["admit"], "message": _msg("user", _text("hi"))},
    {"name": "admitted_stopped", "actions": ["admit", "stop"], "message": _msg("user", _text("hi"))},
    {"name": "history_answered", "history": [
        _msg("user", _text("q")), _msg("assistant", _text("the answer"))]},
    {"name": "history_long", "history": _long_history(60)},
    {"name": "history_long_admitted", "history": _long_history(23), "actions": ["admit"],
     "message": _msg("user", _text("and now?"))},
    {"name": "after_text_turn", "actions": ["turn"], "message": _msg("user", _text("hi")),
     "reply": "hello there"},
    {"name": "after_text_turn_rearmed", "actions": ["turn", "rearm"], "message": _msg("user", _text("hi")),
     "reply": "hello there"},
    {"name": "after_text_turn_with_usage", "actions": ["turn"], "message": _msg("user", _text("hi")),
     "script": [
         {"name": "message_start", "payload": {}},
         {"name": "content_block_start", "payload": {"kind": "text"}},
         {"name": "content_block_delta", "payload": {"text": "counted answer"}},
         {"name": "content_block_stop", "payload": {}},
         {"name": "usage", "payload": {"input_tokens": 120, "output_tokens": 7}},
         {"name": "message_stop", "payload": {"stop_reason": "end_turn"}},
     ]},
    {"name": "after_provider_failure", "actions": ["turn"], "message": _msg("user", _text("hi")),
     "provider_raises": "boom"},
    {"name": "approval_parked", "tools": ["Sandbox"], "actions": ["turn"],
     "message": _msg("user", _text("run ls")),
     "script": [
         {"name": "message_start", "payload": {}},
         {"name": "tool_use_start", "payload": {"tool_call_id": "toolu_sb", "tool_name": "Sandbox"}},
         {"name": "tool_use_stop", "payload": {"tool_call_id": "toolu_sb", "final_input": {"cmd": "ls"}}},
         {"name": "message_stop", "payload": {"stop_reason": "tool_use"}},
     ]},
    {"name": "batch_reserved", "actions": ["reserve"],
     "reserve": [["Read", "toolu_r1", {"path": "a.txt"}],
                 ["Write", "toolu_w1", {"path": "b.txt", "content": "ünïcode"}]]},
    {"name": "terminal_candidate", "actions": ["set"],
     "set": {"terminal_candidate": {"text": "the first draft", "assistant_message_idx": 3},
             "terminal_candidate_reveto_used": True,
             "pre_dispatch_terminal_verify_used": True}},
    {"name": "live_thinking_enabled", "actions": ["set"], "set": {"live_thinking_enabled": True}},
    {"name": "continuity_records", "actions": ["records"], "records": {
        "active_rule_paths": ["docs/AGENTS.md"],
        "discovered_rules": [{"path": "docs/AGENTS.md", "body": "be brief", "origin": "workspace"}],
        "session_grants": [{"kind": "program", "value": "git"}],
        "profile_audit": [{"actor": "user", "profile": "careful"}],
        "spans": [{"name": "tool", "attributes": {"tool": "Read", "recovery": True}}],
        "usage_rows": [{"seq": 1, "kind": "inference", "run_id": "r", "operation_id": None,
                        "input_tokens": 12, "output_tokens": 3, "success": True}],
        "lanes": [{"lane_id": "main", "cursor": 2, "model": "m", "toolset": ["Read"],
                   "locked_by": None, "diverged": False}],
    }},
]


class _Sandbox(Tool):
    """A tool of the ``sandbox`` side-effect class; it never runs here."""

    side_effect_class = "sandbox"

    @property
    def name(self) -> str:
        return "Sandbox"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(name="Sandbox", description="runs a command",
                              parameters=ToolParameterSchema(properties={"cmd": {"type": "string"}},
                                                             required=[]))

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:  # noqa: ARG002
        return ToolResult(tool_call_id="", content="ran")


TOOLS = {"Sandbox": _Sandbox}


def _zeros(minted: str) -> str:
    """``int_<hex>`` / ``op_<hex>`` / ``res_<hex>`` as zeros of the same shape."""
    prefix, _, digits = minted.partition("_")
    return f"{prefix}_{'0' * len(digits)}"


def _stable(snap: dict[str, Any]) -> dict[str, Any]:
    for interrupt in snap.get("pending_interrupts") or []:
        interrupt["interrupt_id"] = _zeros(interrupt["interrupt_id"])
    for intent in snap.get("open_intents") or []:
        intent["operation_id"] = _zeros(intent["operation_id"])
        intent["reserved_result_ids"] = [_zeros(r) for r in intent["reserved_result_ids"]]
    return snap


def _build(case: dict[str, Any], llm: InMemoryLLMProvider) -> QueryEngine:
    fields: dict[str, Any] = {"run_id": "r", "tenant_id": "t", "account_id": "t",
                              "session_id": "s", "model_name": "m",
                              "tool_rules_mark_key": MARK_KEY}
    for key, value in case.get("config", {}).items():
        if key == "verification_delivery":
            value = VerificationDelivery(value)
        elif key == "trimmed_tool_result_ids":
            value = tuple(value)
        fields[key] = value
    fields["rc"] = LoopConstants(**case.get("rc", {}))
    return QueryEngine(
        config=QueryEngineConfig(**fields),
        llm_provider=llm, tool_registry=InMemoryToolRegistry(), event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())


class _Clock:
    def __init__(self) -> None:
        self.mono = CLOCK["monotonic"]

    def install(self) -> None:
        clock = self
        qe_module.time = types.SimpleNamespace(  # type: ignore[attr-defined]
            monotonic=lambda: clock.mono, time=lambda: CLOCK["time"])


async def _admit_only(engine: QueryEngine, message: Message) -> None:
    seen: list[dict[str, Any]] = []

    async def capture() -> None:
        seen.append(engine.snapshot())
        raise _Stop

    engine._persist_snapshot = capture  # type: ignore[method-assign]
    gen = engine.run(message)
    try:
        await gen.__anext__()
    except _Stop:
        pass
    finally:
        del engine._persist_snapshot


class _Stop(Exception):
    pass


def _raising(message: str) -> Any:
    """A ``stream_with_tools`` whose stream raises ``RuntimeError(message)``."""

    async def stream(*_args: Any, **_kwargs: Any) -> Any:
        raise RuntimeError(message)
        yield  # pragma: no cover

    return stream


async def _case(case: dict[str, Any]) -> dict[str, Any]:
    clock = _Clock()
    clock.install()
    llm = InMemoryLLMProvider()
    engine = _build(case, llm)
    if "history" in case:
        engine.history = [Message.model_validate(m) for m in case["history"]]
    for tool in case.get("tools", []):
        engine.tools.register(TOOLS[tool]())
    for action in case.get("actions", []):
        if action == "admit":
            await _admit_only(engine, Message.model_validate(case["message"]))
        elif action == "stop":
            engine.stop()
        elif action == "rearm":
            engine.rearm()
        elif action == "turn":
            if "provider_raises" in case:
                llm.stream_with_tools = _raising(case["provider_raises"])  # type: ignore[method-assign]
            elif "script" in case:
                llm.queue_scripted_stream([LLMStreamEvent(**e) for e in case["script"]])
            else:
                llm.queue_response(text=case["reply"])
            async for _ in engine.run(Message.model_validate(case["message"])):
                pass
        elif action == "reserve":
            for tool_name, call_id, arguments in case["reserve"]:
                engine.open_intents.append(commit_intent(
                    tool_name=tool_name, tool_call_id=call_id, rc=engine.config.rc,
                    arguments=arguments, state=RESERVED, roles=engine.config.tool_roles))
        elif action == "set":
            for key, value in case["set"].items():
                setattr(engine, f"_{key}", value)
        elif action == "records":
            from protocore.runtime.lanes import Lane
            from protocore.runtime.permission_widen import CommandGrant
            from protocore.runtime.rules_activation import RuleFile
            from protocore.runtime.telemetry import Span
            from protocore.runtime.usage_ledger import UsageRow

            made = {"discovered_rules": RuleFile, "session_grants": CommandGrant,
                    "spans": Span, "usage_rows": UsageRow, "lanes": Lane}
            for key, rows in case["records"].items():
                kind = made.get(key)
                setattr(engine, key, [
                    kind(**{k: tuple(v) if k == "toolset" else v for k, v in row.items()})
                    if kind else row
                    for row in rows
                ])
        else:
            raise SystemExit(f"unknown action {action}")
    clock.mono = CLOCK["later"]
    snap = _stable(engine.snapshot())
    if "turn" in case.get("actions", []):
        for message in snap["history"]:
            message["created_at"] = CREATED
    return {**case, "clock": CLOCK, "mark_key": MARK_KEY, "snapshot": snap}


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=OUT)
    args = parser.parse_args()
    lines = [json.dumps(asyncio.run(_case(case)), ensure_ascii=False, separators=(",", ":"))
             for case in CASES]
    args.out.write_text("\n".join(lines) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
