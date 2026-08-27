# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Print what every model answers to every dump request, in one stable form.

`model_dump` and `model_dump_json` take a dozen keywords, and each one has to
mean here what it means on the reference: a field left out has to stay out, a
selection has to reach as far in, and a keyword that is not one of the
reference's has to be refused. Run this file under the reference interpreter
and under the wheel and diff the two outputs; every line is one call, and a
disagreement is a line.

    <reference python> export/analysis/dump_matrix.py > a.txt
    <wheel python>     export/analysis/dump_matrix.py > b.txt
    diff a.txt b.txt

What is normalised away, and why it is not part of the question: a member of an
enumeration prints as its value, a sequence prints as a list whatever container
holds it, and an identifier or a stamp minted at construction prints as a
placeholder. None of those is what a keyword decides.
"""
from __future__ import annotations

import datetime as dt
import json
import re
from enum import Enum

FIXED = dt.datetime(2024, 1, 2, 3, 4, 5, 678901, tzinfo=dt.timezone.utc)
UUID_RE = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
STAMP_RE = re.compile(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})?")


def norm(value):
    if isinstance(value, Enum):
        return norm(value.value)
    if isinstance(value, dict):
        return {str(k): norm(v) for k, v in value.items()}
    if isinstance(value, (set, frozenset)):
        return sorted(norm(v) for v in value)
    if isinstance(value, (list, tuple)):
        return [norm(v) for v in value]
    if isinstance(value, dt.datetime):
        return "<stamp>"
    if isinstance(value, str):
        if UUID_RE.fullmatch(value):
            return "<uuid>"
        if STAMP_RE.fullmatch(value):
            return "<stamp>"
        return value
    if isinstance(value, float):
        return round(value, 12)
    return value


def norm_text(text):
    text = UUID_RE.sub("<uuid>", text)
    text = STAMP_RE.sub("<stamp>", text)
    return text


def show(value):
    return json.dumps(norm(value), sort_keys=True, ensure_ascii=True, default=str)


def models():
    from protocore.contracts import types as T
    from protocore.contracts.runtime_constants import RuntimeConstants
    from protocore.contracts import verification as V
    from protocore.contracts import attempt_ledger as AL
    from protocore.contracts import memory as M
    from protocore.contracts import resilience as R
    from protocore.contracts import skills as S
    from protocore.tools import ask_user as A
    from protocore.contracts import tool_action_preconditions as TAP
    from protocore.contracts import terminal_answer_validation as TAV
    from protocore.contracts import tool_registry as TR
    from protocore.contracts import llm as L
    from protocore.contracts import workspace as W
    from protocore.contracts import tools as TL
    from protocore.runtime.events.envelope import TurnEvent

    text = T.TextBlock(text="x")
    out = [
        ("TextBlock", lambda: text),
        ("TextBlock.full", lambda: T.TextBlock(text="y", visibility="hidden", kind="text")),
        ("ThinkingBlock", lambda: T.ThinkingBlock(text="t")),
        ("ToolUseBlock", lambda: T.ToolUseBlock(tool_call_id="c1", name="n", arguments_json="{}")),
        ("ToolResultBlock", lambda: T.ToolResultBlock(tool_call_id="c1", content="ok")),
        ("ToolResultBlock.flag", lambda: T.ToolResultBlock(tool_call_id="c1", content="ok", is_error=False)),
        ("ImageRefBlock", lambda: T.ImageRefBlock(blob_ref="b")),
        ("Message", lambda: T.Message(role="assistant", content_blocks=[text])),
        ("Message.meta", lambda: T.Message(role="assistant", content_blocks=[text], metadata={"a": None, "b": {"c": None}})),
        ("Message.stamped", lambda: T.Message(role="user", content_blocks=[T.TextBlock(text="ключ")], created_at=FIXED)),
        ("ToolCall", lambda: T.ToolCall(name="n", arguments={"a": 1}, id="i")),
        ("ToolResult", lambda: T.ToolResult(tool_call_id="c", content="r")),
        ("Todo", lambda: T.Todo(content="do", id="t1")),
        ("Session", lambda: T.Session(id="s", tenant_id="t")),
        ("Run", lambda: T.Run(id="r", tenant_id="t", session_id="s")),
        ("RunState", lambda: T.RunState(run_id="r", tenant_id="t", status="running")),
        ("ExecutionReport", lambda: T.ExecutionReport(run_id="r", status="completed", llm_calls=[T.LLMCallRecord(model="m", call_id="c")])),
        ("LLMCallRecord", lambda: T.LLMCallRecord(model="m", call_id="c")),
        ("ToolCallRecord", lambda: T.ToolCallRecord(tool_call_id="c", name="n", arguments_json="{}", success=True)),
        ("SkillManifest", lambda: T.SkillManifest(id="s", name="n", description="d")),
        ("SubagentDef", lambda: T.SubagentDef(id="s", tenant_id="t", name="n", description="d", system_prompt="p")),
        ("SubagentResult", lambda: T.SubagentResult(subagent_id="s", parent_run_id="r", output="o", success=True)),
        ("SubagentTask", lambda: T.SubagentTask(subagent_id="s", parent_run_id="r", task_prompt="p")),
        ("ToolDefinition", lambda: T.ToolDefinition(name="n", description="d", parameters={"type": "object"})),
        ("ToolParameterSchema", lambda: T.ToolParameterSchema()),
        ("ToolPrecondition", lambda: T.ToolPrecondition(tool="t")),
        ("ToolPrecondition.calls", lambda: T.ToolPrecondition(tool="t", calls=1)),
        ("CompactionSourceRef", lambda: T.CompactionSourceRef(blob_ref="b", original_tokens=3, sha256="s")),
        ("BlobMetadata", lambda: T.BlobMetadata(ref="b", tenant_id="t", content_type="text/plain", size_bytes=1, sha256="s")),
        ("Event", lambda: T.Event(run_id="r", name="n", id="e")),
        ("AgentEnvelope", lambda: T.AgentEnvelope(kind="result", payload="hi", id="env")),
        ("RuntimeConstants", lambda: RuntimeConstants(model_context_window=1234)),
        ("RuntimeConstants.plain", lambda: RuntimeConstants()),
        ("RunTreeOrigin", lambda: V.RunTreeOrigin(run_id="r", root_run_id="r", depth=0)),
        ("EvidenceRecord", lambda: V.EvidenceRecord(record_id="e", origin=V.RunTreeOrigin(run_id="r", root_run_id="r", depth=0), producer_id="p", producer_revision="1", subject_id="s", subject_reference="ref", digest="d")),
        ("RequirementsManifest", lambda: V.RequirementsManifest(revision="1")),
        ("ArtifactDeclaration", lambda: V.ArtifactDeclaration(artifact_id="a", reference="r", media_type="text/plain", size_bytes=1, digest="d")),
        ("DeliverableDeclaration", lambda: AL.DeliverableDeclaration(path="out.txt")),
        ("AttemptLedger", lambda: AL.AttemptLedger(run_id="r")),
        ("ScopeRef", lambda: M.ScopeRef(scope="user", scope_key="k")),
        ("MemoryRecord", lambda: M.MemoryRecord(id="m", tenant_id="t", scope="user", text="x", created_at=FIXED, updated_at=FIXED)),
        ("ResilienceDecision", lambda: R.ResilienceDecision(error_class="rate_limited", action="retry")),
        ("RetryBudgetState", lambda: R.RetryBudgetState(tokens=1.0, max_tokens=2.0, token_ratio=0.5, suppress_below_ratio=0.25)),
        ("TransportCallSpec", lambda: R.TransportCallSpec()),
        ("SkillIndexEntry", lambda: S.SkillIndexEntry(id="s", name="n", description="d")),
        ("SkillFileRef", lambda: S.SkillFileRef(path="p", size_bytes=1, mime_type="text/plain", content_hash="h")),
        ("AskUserOption", lambda: A.AskUserOption(label="l")),
        ("AskUserQuestion", lambda: A.AskUserQuestion(question="q?", options=[A.AskUserOption(label="l")])),
        ("ToolActionPreconditionPredicate", lambda: TAP.ToolActionPreconditionPredicate(name="p", kind="tool_called")),
        ("TerminalAnswerRefRule", lambda: TAV.TerminalAnswerRefRule(name="r", kind="observed_paths")),
        ("ToolVisibilityPolicy", lambda: TR.ToolVisibilityPolicy()),
        ("LLMResponse", lambda: L.LLMResponse(message=T.Message(role="assistant", content_blocks=[T.TextBlock(text="a")], created_at=FIXED), stop_reason="end_turn")),
        ("WorkspaceScopeRef", lambda: W.WorkspaceScopeRef(scope="session", scope_key="k")),
        ("ToolContext", lambda: TL.ToolContext(tenant_id="t", run_id="r", session_id="s")),
        ("TurnEvent", lambda: TurnEvent(type="message_start", run_id="r", id="e", server_ts_ms=1700000000000)),
    ]
    return out


def calls(keys):
    first = keys[0] if keys else "nope"
    two = keys[:2] if len(keys) >= 2 else keys
    yield "dump", {}
    yield "dump", {"mode": "json"}
    yield "dump", {"exclude_unset": True}
    yield "dump", {"exclude_defaults": True}
    yield "dump", {"exclude_none": True}
    yield "dump", {"by_alias": True}
    yield "dump", {"mode": "json", "exclude_none": True}
    yield "dump", {"mode": "json", "exclude_unset": True}
    yield "dump", {"mode": "json", "exclude_defaults": True}
    yield "dump", {"exclude": {first}}
    yield "dump", {"include": {first}}
    yield "dump", {"include": list(two)}
    yield "dump", {"include": tuple(two)}
    yield "dump", {"include": frozenset(two)}
    yield "dump", {"exclude": {first: True}}
    yield "dump", {"exclude": {first: ...}}
    yield "dump", {"include": {first: True}, "exclude": {first}}
    yield "dump", {"exclude": {"nope"}}
    yield "dump", {"include": {"nope"}}
    yield "dump", {"exclude": {1}}
    yield "dump", {"include": {"__all__": True}}
    yield "dump", {"context": None, "round_trip": True, "warnings": True, "serialize_as_any": True}
    yield "dump", {"exclude_none": True, "exclude_defaults": True, "exclude_unset": True}
    yield "json", {}
    yield "json", {"indent": 2}
    yield "json", {"indent": 0}
    yield "json", {"ensure_ascii": True}
    yield "json", {"exclude_none": True}
    yield "json", {"exclude_unset": True}
    yield "json", {"exclude_defaults": True}
    yield "json", {"exclude": {first}}
    yield "json", {"include": {first}}
    yield "json", {"indent": 2, "exclude_none": True}


NESTED = [
    ("dump", {"include": {"content_blocks": {0: {"text"}}}}),
    ("dump", {"exclude": {"content_blocks": {0: {"visibility"}}}}),
    ("dump", {"include": {"content_blocks": {"__all__": {"text"}}}}),
    ("dump", {"exclude": {"content_blocks": {0}}}),
    ("dump", {"include": {"content_blocks": {-1: True}}}),
    ("dump", {"exclude": {"content_blocks": {"__all__": {"kind"}}}}),
    ("dump", {"exclude": {"metadata": {"a"}}}),
    ("dump", {"include": {"metadata": {"a"}}}),
    ("dump", {"include": {"metadata": {"__all__": True}}}),
    ("dump", {"include": {"content_blocks": {"__all__": {"text"}, 0: {"kind"}}}}),
    ("dump", {"exclude": {"llm_calls": {"__all__": {"call_id"}}}}),
]


def rebuilds(model):
    """The other ways a caller gets one of these, beyond its constructor.

    A copy and a document read back are the other two, and what a dump then
    reports of them is what says whether the record of who supplied what
    survived the rebuild.
    """
    cls = type(model)
    dumped = model.model_dump()
    # A scalar field, so what the update probe reports is the copy and not the
    # reference's habit of writing an unvalidated mapping where a model was.
    scalar = next(
        (k for k, v in dumped.items() if isinstance(v, (str, int, float, bool))),
        None,
    )
    out = [
        ("validate", lambda: cls.model_validate(dumped)),
        ("validate_instance", lambda: cls.model_validate(model)),
        ("validate_json", lambda: cls.model_validate_json(model.model_dump_json())),
        ("copy", lambda: model.model_copy()),
    ]
    if scalar is not None:
        out.append(("copy_update", lambda: model.model_copy(update={scalar: dumped[scalar]})))
    return out


def run():
    for name, make in models():
        try:
            model = make()
            keys = list(model.model_dump())
        except Exception as exc:
            print(f"{name} !! build {type(exc).__name__}: {str(exc).splitlines()[0]}")
            continue
        for kind, kwargs in calls(keys):
            label = f"{name} {kind} {sorted(kwargs)}"
            try:
                if kind == "dump":
                    print(f"{label} = {show(model.model_dump(**kwargs))}")
                else:
                    print(f"{label} = {norm_text(model.model_dump_json(**kwargs))!r}")
            except Exception as exc:
                print(f"{label} !! {type(exc).__name__}: {exc}")
        for kind, kwargs in NESTED:
            label = f"{name} nested {kwargs}"
            try:
                print(f"{label} = {show(model.model_dump(**kwargs))}")
            except Exception as exc:
                print(f"{label} !! {type(exc).__name__}: {exc}")
        for probe, rebuilt in rebuilds(model):
            label = f"{name} rebuilt {probe}"
            try:
                built = rebuilt()
            except Exception as exc:
                print(f"{label} !! {type(exc).__name__}: {str(exc).splitlines()[0]}")
                continue
            for kwargs in ({}, {"exclude_unset": True}, {"exclude_defaults": True}):
                try:
                    print(f"{label} {sorted(kwargs)} = {show(built.model_dump(**kwargs))}")
                except Exception as exc:
                    print(f"{label} {sorted(kwargs)} !! {type(exc).__name__}: {exc}")
        for probe in ("bogus", "positional", "bad-include", "dump-json-bogus"):
            label = f"{name} probe {probe}"
            try:
                if probe == "bogus":
                    model.model_dump(bogus=1)
                elif probe == "positional":
                    model.model_dump("json")
                elif probe == "bad-include":
                    model.model_dump(include=5)
                else:
                    model.model_dump_json(nope=1)
                print(f"{label} = no error")
            except Exception as exc:
                print(f"{label} !! {type(exc).__name__}: {exc}")


if __name__ == "__main__":
    run()
