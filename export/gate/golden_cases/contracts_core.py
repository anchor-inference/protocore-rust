# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the core's data contracts, read off the pinned package.

Run with the interpreter of the pinned upstream package (the one
`export/UPSTREAM` names); it writes `export/gate/golden/contracts_core.jsonl`,
which `crates/protocore/tests/golden_contracts_core.rs` replays against the
Rust contracts:

    <pinned python> export/gate/golden_cases/contracts_core.py

Each line is one case: a model name, a JSON input, and what
`Model.model_validate_json` did with it - the `model_dump(mode="json")` of
the result, or the first error. A value a default factory made (a fresh uuid,
the current time) cannot be compared; it is written as `"<uuid>"` or
`"<datetime>"` and the replay checks only its shape. `call` cases record the
result of a function or method on a validated model.
"""

from __future__ import annotations

import json
import sys

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    # Ask the pin again and compare with the file in the tree (the gate runs this).
    sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/contracts_core.py", "contracts_core.jsonl", ["--out", "{out}"],
                           to_file=True))
from datetime import datetime
from pathlib import Path
from typing import Any

from pydantic import BaseModel, ValidationError

from protocore.contracts import (
    attempt_ledger,
    events,
    evidence,
    hooks,
    interrupt,
    llm,
    middleware,
    observability,
    outcome,
    recovery,
    resilience,
    step_settings,
    tool_outcome,
    tool_registry,
    tool_retrieval,
    types,
)

OUT = Path(__file__).resolve().parents[1] / "golden" / "contracts_core.jsonl"


class _Datetime(BaseModel):
    value: datetime


class _Int(BaseModel):
    value: int


class _Float(BaseModel):
    value: float


class _Bool(BaseModel):
    value: bool


SCALARS: dict[str, type[BaseModel]] = {
    "datetime": _Datetime,
    "int": _Int,
    "float": _Float,
    "bool": _Bool,
}

MODELS: dict[str, type[BaseModel]] = {
    name: getattr(module, name)
    for module, names in (
        (
            types,
            [
                "TextBlock",
                "ThinkingBlock",
                "ImageRefBlock",
                "ToolResultImage",
                "ToolUseBlock",
                "ToolResultBlock",
                "Message",
                "ToolCall",
                "ToolResult",
                "ToolPrecondition",
                "Event",
                "Run",
                "RunState",
                "Session",
                "Todo",
                "SkillManifest",
                "SubagentDef",
                "SubagentResult",
                "BlobMetadata",
                "AgentEnvelope",
                "LLMCallRecord",
                "ToolCallRecord",
                "ExecutionReport",
                "CompactionSourceRef",
                "ToolParameterSchema",
                "ToolDefinition",
                "SubagentTask",
            ],
        ),
        (
            attempt_ledger,
            ["DeliverableDeclaration", "VerificationRecord", "AttemptRecord", "AttemptLedger"],
        ),
        (
            evidence,
            [
                "RequirementsManifest",
                "ArtifactDeclaration",
                "CitationSpan",
                "RunTreeOrigin",
                "EvidenceRecord",
                "EvidenceProducerBinding",
                "ToolEvidenceContext",
                "InheritedEvidencePrefix",
                "EvidenceLedger",
                "EvidenceLedgerReference",
                "CandidateBundle",
                "VerificationFinding",
                "VerificationResourceUse",
                "VerificationCheckResult",
                "VerificationReport",
                "CandidateReleasedProjection",
                "VerificationLifecycle",
            ],
        ),
        (
            llm,
            [
                "ProviderFailure",
                "LLMObservabilityContext",
                "LLMRequest",
                "LLMResponseUsage",
                "LLMStreamEvent",
                "ProviderDelta",
                "LLMResponse",
                "VisionSupport",
            ],
        ),
        (hooks, ["HookResult", "HookSpec", "HookInvocation"]),
        (
            middleware,
            ["LifecycleScope", "LifecycleContext", "LifecycleDecision", "LifecycleFailure", "LifecycleOutcome"],
        ),
        (outcome, ["RunCause"]),
        (resilience, ["ResilienceDecision", "RetryBudgetState", "TransportCallSpec"]),
        (tool_outcome, ["ToolInvocationRecord"]),
        (step_settings, ["StepSettings"]),
        (observability, ["ManifestValue", "RequestManifest"]),
        (tool_registry, ["ToolVisibilityPolicy", "ToolGroup"]),
    )
    for name in names
}

# Fields filled by a default factory, per model, and the shape they have.
GENERATED: dict[str, dict[str, str]] = {
    "Message": {"created_at": "<datetime>"},
    "ToolCall": {"id": "<uuid>"},
    "Event": {"id": "<uuid>", "created_at": "<datetime>"},
    "Run": {"created_at": "<datetime>", "updated_at": "<datetime>"},
    "RunState": {"started_at": "<datetime>"},
    "Session": {"created_at": "<datetime>", "last_message_at": "<datetime>"},
    "Todo": {"id": "<uuid>", "created_at": "<datetime>"},
    "BlobMetadata": {"created_at": "<datetime>"},
    "AgentEnvelope": {"id": "<uuid>", "created_at": "<datetime>"},
    "LLMCallRecord": {"call_id": "<uuid>"},
    "DeliverableDeclaration": {"declared_at": "<datetime>"},
    "VerificationRecord": {"when": "<datetime>"},
    "AttemptRecord": {"started_at": "<datetime>"},
    "EvidenceRecord": {"observed_at": "<datetime>"},
}

DATETIME_INPUTS: list[Any] = [
    "2026-01-02T03:04:05Z",
    "2026-01-02T03:04:05.123Z",
    "2026-01-02T03:04:05.000000Z",
    "2026-01-02T03:04:05.1234567890123",
    "2026-01-02T03:04",
    "2026-01-02 03:04",
    "2026-01-02_03:04:05",
    "2026-01-02t03:04:05z",
    "2026-01-02T03:04:05,5",
    "2026-01-02T03:04:05+0130",
    "2026-01-02T03:04:05+01:30",
    "2026-01-02T03:04:05-00:00",
    "2026-01-02T03:04:05+00:00",
    "2026-01-02T03:04:05.5-00:30",
    "2026-01-02T03:04:05\u221205:00",
    "2026-01-02T03:04:05\u2212x",
    "2026-01-02T03:04:05+23:59",
    "2026-01-02T03:04:05+24:00",
    "2026-01-02T03:04:05+01:60",
    "2026-01-02T03:04:05+01",
    "2026-01-02T03:04:05+01:30:15",
    "2026-01-02T03:04:60",
    "2026-01-02T24:00:00",
    "2026-01-02T23:60:00",
    "2026-02-29T00:00:00",
    "2024-02-29T00:00:00",
    "1900-02-29T00:00:00",
    "2000-02-29T00:00:00",
    "2026-13-01T00:00:00",
    "2026-00-01T00:00:00",
    "2026-01-00T00:00:00",
    "2026-04-31T00:00:00",
    " 2026-01-02T03:04:05",
    "2026-01-02T03:04:05 ",
    "2026-01-02T03:04:05.",
    "2026-01-02T03:04:05.Z",
    "20260102T030405",
    "2026-1-02T03:04:05",
    "+2026-01-02T03:04:05",
    "2026-01-02T3:04:05",
    "2026-01-02T03",
    "2026-01-02T",
    "2026-01-02T03:04:05Z[UTC]",
    "2026-01-02T03:04:05+01:00Z",
    "2026-01-02T03:04:05.123Z+01:00",
    "2026-01-02",
    "2026-02-30",
    "2026-01-02x",
    "2026/01/02",
    "9999-12-31T23:59:59.999999Z",
    "0001-01-01T00:00:00",
    "0000-01-01T00:00:00",
    "",
    "nan",
    "inf",
    "now",
    "0",
    "-0",
    "1",
    "-1",
    "+1",
    "00001",
    "1.",
    ".5",
    "-.5",
    "1.5",
    "-1.5",
    "1.5e2",
    "1.0e10",
    "1e3",
    "17e8",
    "1_000",
    "0x10",
    " 1700000000",
    "1 ",
    "1a",
    "1-1",
    "1.5.5",
    "1700000000",
    "1700000000.5",
    "1700000000.123456789",
    "1700000000.1234565",
    "1700000000.1234575",
    "1700000000.9999996",
    "0.0000005",
    "0.0000015",
    "1.0000004",
    "1.9999996",
    "-0.9999996",
    "-1.123456789",
    "19999999999.5",
    "19999999999.9999996",
    "-19999999999.5",
    "20000000000",
    "20000000000.0",
    "20000000000.5",
    "-20000000000",
    "-20000000000.5",
    "20000000001",
    "-20000000001",
    "1700000000000",
    "1700000000000.5",
    "253402300799",
    "253402300800",
    "253402300799999",
    "253402300799999.9",
    "253402300800000",
    "99999999999999",
    "-62135596800000",
    "-62135596800001",
    "-62167219200000",
    "-62167219200001",
    "9223372036854775807",
    "9223372036854775808",
    "-9223372036854775808",
    "12345678901234567890.5",
    "-100000000000000",
    "999999999999999999",
    "-999999999999999999",
    "-62167219201000",
    "-100000000000000000.5",
    "253402300800000.5",
    "-1e30",
    "86400",
    "86401",
    "99999999999999999999",
    0,
    1,
    -1,
    1.5,
    -1.5,
    -4e-07,
    -0.9999996,
    1700000000,
    1700000000.1234567,
    1700000000.0000005,
    1700000000.9999995,
    1e10,
    2e10,
    20000000000.5,
    19999999999.5,
    20000000001,
    20000000001.5,
    -20000000000,
    -20000000000.5,
    -20000000001,
    -20000000001.5,
    1700000000000,
    1700000000000.5,
    1.7e12,
    253402300799,
    253402300800,
    253402300799999,
    253402300800000,
    -62135596800,
    -62135596801,
    -62135596800000,
    -62135596800001,
    1e19,
    -1e19,
    1e20,
    9007199254740993,
    9223372036854775807,
    -9223372036854775808,
    999999999999999999,
    -999999999999999999,
    1000000000000000000,
    -1000000000000000000,
    18446744073709551615,
    True,
    False,
    None,
    [],
    {},
]

INT_INPUTS: list[Any] = [
    1, 1.0, 1.5, -0.0, "1", " 1 ", "1.0", "1.00", "1.", "1.5", "+1", "-1", "1_000", "_1", "1__0", "1_",
    "0x1", "1e3", True, False, None, "true", "", "0", "00", "-0", "2.0", "\uff11", "\t7\n", 2**62,
    -(2**62), 1e300, 9007199254740992.0, [], {},
]

FLOAT_INPUTS: list[Any] = [
    1, 1.0, 1.5, -0.0, "1", " 1 ", "1.0", "1.5", "+1", "-1", "1_000", "1__0", "_1", "0x1", "1e3", "1E3",
    ".5", "5.", "-.5", "1e", "e3", True, False, None, "true", "", "nan", "NaN", "-nan", "inf", "-inf",
    "Infinity", "+Infinity", "infinite", "1e400", "\uff11", 1e300, [], {},
]

BOOL_INPUTS: list[Any] = [
    1, 0, 2, -1, 1.0, 0.0, -0.0, 1.5, "1", "0", " 1", "1.0", "true", "True", "TRUE", "false", "yes",
    "no", "on", "off", "t", "f", "y", "n", "Y", "On", "", "00", None, True, False, [], {},
]

TS = "2026-01-02T03:04:05.123456Z"
ROOT = {"run_id": "r", "root_run_id": "r", "depth": 0}
CHILD = {"run_id": "c", "root_run_id": "r", "depth": 1, "parent_run_id": "r", "subagent_id": "s"}
RECORD = {
    "record_id": "e1",
    "origin": ROOT,
    "producer_id": "p",
    "producer_revision": "1",
    "subject_id": "s",
    "subject_reference": "ref",
    "digest": "d",
    "observed_at": TS,
    "metadata": {"z": 1, "a": {"y": [{"b": 1, "a": 2}], "x": None}},
}
SHA = "a" * 64

MODEL_CASES: list[tuple[str, Any]] = [
    ("TextBlock", {"text": "hi"}),
    ("TextBlock", {"kind": "text", "text": "hi", "visibility": "public"}),
    ("TextBlock", {"text": "hi", "visibility": "hidden"}),
    ("TextBlock", {"text": "hi", "visibility": "HIDDEN"}),
    ("TextBlock", {"kind": "thinking", "text": "hi"}),
    ("TextBlock", {"text": 1}),
    ("TextBlock", {}),
    ("TextBlock", {"text": "x", "extra": 1}),
    ("ThinkingBlock", {"text": "t"}),
    ("ImageRefBlock", {"blob_ref": "b"}),
    ("ImageRefBlock", {"blob_ref": "b", "mime_type": "image/jpeg"}),
    ("ToolResultImage", {"blob_ref": "b"}),
    ("ToolResultImage", {"data": "aGVsbG8=", "mime_type": "image/jpeg", "width": 2, "height": "3"}),
    ("ToolResultImage", {"data": "aGVsbG8", "mime_type": "image/jpeg"}),
    ("ToolResultImage", {"data": "!!!!"}),
    ("ToolResultImage", {"data": ""}),
    ("ToolResultImage", {"blob_ref": ""}),
    ("ToolResultImage", {"blob_ref": "b", "data": "aGk="}),
    ("ToolResultImage", {}),
    ("ToolResultImage", {"blob_ref": "b", "mime_type": "text/plain"}),
    ("ToolResultImage", {"blob_ref": "b", "width": 0}),
    ("ToolResultImage", {"blob_ref": "b", "metadata": {"scale": 2.5, "origin": [0, 0]}}),
    ("ToolResultImage", {"blob_ref": "b", "metadata": {}}),
    ("ToolUseBlock", {"tool_call_id": "c", "name": "Read", "arguments_json": "{}"}),
    ("ToolUseBlock", {"tool_call_id": "c", "name": "Read", "arguments_json": "x" * (128 * 1024 + 1)}),
    ("ToolUseBlock", {"tool_call_id": "c", "name": "Read", "arguments_json": "\u00e9" * (64 * 1024 + 1)}),
    ("ToolResultBlock", {"tool_call_id": "c", "content": "ok"}),
    (
        "ToolResultBlock",
        {
            "tool_call_id": "c",
            "content": "ok",
            "is_error": "yes",
            "metadata": {"k": [1, {"n": None}]},
            "path": "a.md",
            "images": [{"blob_ref": "b1"}, {"data": "aGk=", "mime_type": "image/gif"}],
        },
    ),
    ("ToolResultBlock", {"tool_call_id": "c", "content": "ok", "images": [{"blob_ref": "b"}] * 17}),
    ("Message", {"role": "user", "created_at": TS}),
    ("Message", {"role": "user", "content_blocks": [{"text": "x"}], "created_at": TS}),
    ("Message", {"role": "user", "content_blocks": [{"text": "x"}, {"text": "y"}], "created_at": TS}),
    (
        "Message",
        {
            "role": "assistant",
            "content_blocks": [
                {"kind": "thinking", "text": "t"},
                {"text": "a", "visibility": "collapsed"},
                {"tool_call_id": "c1", "name": "Read", "arguments_json": "{\"path\":\"a\"}"},
                {"blob_ref": "img"},
            ],
            "reasoning_content": "because",
            "reasoning_items": [{"id": "r1", "encrypted": "x"}],
            "created_at": "2026-01-02T03:04:05+03:00",
            "metadata": {"protocore.synthetic_recovery": "soft_stop"},
        },
    ),
    ("Message", {"role": "assistant", "reasoning_items": [], "created_at": TS}),
    ("Message", {"role": "user", "reasoning_content": "x", "created_at": TS}),
    ("Message", {"role": "user", "reasoning_items": [{"a": 1}], "created_at": TS}),
    ("Message", {"role": "user", "reasoning_items": [], "created_at": TS}),
    ("Message", {"role": "tool", "content_blocks": [{"tool_call_id": "c", "content": "r"}], "created_at": TS}),
    ("Message", {"role": "nobody", "created_at": TS}),
    ("Message", {"role": "user", "created_at": TS, "origin": "nudge"}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.compaction_summary": True}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.compaction_summary": 1}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.compaction_ledger": {}}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.compaction_ledger": None}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.origin": "wind_down"}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.origin": "elsewhere"}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.synthetic_recovery": "unknown_kind"}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.synthetic_recovery": 0}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.synthetic_recovery": [1]}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.synthetic_recovery": "background_tasks_finished"}}),
    ("Message", {"role": "user", "created_at": TS, "metadata": {"protocore.synthetic_recovery": "tool_call_truncation_recovery"}}),
    ("Message", {"role": "user", "content_blocks": [{"text": "x", "kind": "image_ref"}], "created_at": TS}),
    ("Message", {"role": "user", "content_blocks": [{"nothing": 1}], "created_at": TS}),
    ("Message", {"role": "user", "content_blocks": "x", "created_at": TS}),
    ("Message", {"role": "user"}),
    ("ToolCall", {"id": "c1", "name": "Write", "arguments": {"path": "a", "n": [1, 2.5, None]}}),
    ("ToolCall", {"name": "Write"}),
    ("ToolCall", {"id": "c1", "name": "Write", "truncated_by_output_cap": 1, "args_partial_truncated": "on"}),
    ("ToolCall", {"id": "c1", "name": "Write", "arguments": []}),
    ("ToolResult", {"tool_call_id": "c", "content": "ok"}),
    (
        "ToolResult",
        {
            "tool_call_id": "c",
            "content": "ok",
            "is_error": True,
            "metadata": {"a": 1},
            "model_projection": "p",
            "ui_payload": {"x": [1]},
            "canonical_ref": "r",
            "images": [{"blob_ref": "b"}],
            "path": "p.md",
        },
    ),
    ("ToolResult", {"tool_call_id": "c", "content": "ok", "evidence_records": [RECORD]}),
    ("ToolResult", {"tool_call_id": "c", "content": "ok", "evidence_records": []}),
    ("ToolPrecondition", {"tool": "Read"}),
    ("ToolPrecondition", {"tool": "Read", "calls": "2"}),
    ("ToolPrecondition", {"tool": "Read", "calls": 0}),
    ("Event", {"id": "e", "run_id": "r", "name": "n", "payload": {"a": [1]}, "created_at": TS}),
    ("Event", {"run_id": "r", "name": "n"}),
    ("Run", {"id": "r", "tenant_id": "t", "session_id": "s", "created_at": TS, "updated_at": 1700000000}),
    ("Run", {"id": "r", "tenant_id": "t", "session_id": "s", "status": "paused", "created_at": TS, "updated_at": TS, "detail_blob_ref": "b"}),
    ("RunState", {"run_id": "r", "tenant_id": "t", "status": "running", "current_turn": "3", "started_at": TS}),
    ("Session", {"id": "s", "tenant_id": "t", "created_at": TS, "last_message_at": TS, "metadata": {"k": "v"}}),
    ("Todo", {"id": "t", "content": "do", "status": "in_progress", "created_at": TS}),
    ("Todo", {"id": "t", "content": "do", "status": "done", "created_at": TS}),
    ("SkillManifest", {"id": "s", "name": "n", "description": "d"}),
    ("SkillManifest", {"id": "s", "name": "n", "description": "d", "tenant_id": "t", "bundle_ref": "b"}),
    ("SkillManifest", {"id": "s", "name": "n"}),
    ("SkillManifest", {"id": "s", "name": "n", "description": "d", "tenant_id": 5}),
    (
        "SubagentDef",
        {
            "id": "a",
            "tenant_id": "t",
            "name": "n",
            "description": "d",
            "system_prompt": "p",
            "tool_whitelist": ["Read"],
            "tool_call_soft_caps": {"Read": "3"},
            "max_turns": 2.0,
            "timeout_seconds": "1.5",
            "background": "false",
        },
    ),
    ("SubagentDef", {"id": "a", "tenant_id": "t", "name": "n", "description": "d", "system_prompt": "p", "timeout_seconds": 5}),
    ("SubagentResult", {"subagent_id": "s", "parent_run_id": "p", "output": "o", "success": "true", "declared_deliverables": [{"path": "a.md", "declared_at": TS}]}),
    ("SubagentResult", {"subagent_id": "s", "parent_run_id": "p", "output": "o", "success": True, "declared_deliverables": [{"path": ""}]}),
    ("BlobMetadata", {"ref": "b", "tenant_id": "t", "content_type": "c", "size_bytes": 3, "sha256": "x", "created_at": TS}),
    ("AgentEnvelope", {"id": "e", "kind": "task", "payload": "p", "created_at": TS}),
    ("AgentEnvelope", {"id": "e", "kind": "task", "payload": "p" * 25001, "created_at": TS}),
    ("AgentEnvelope", {"id": "e", "kind": "task", "payload": "\u00e9" * 25000, "created_at": TS}),
    ("LLMCallRecord", {"call_id": "c", "model": "m", "input_tokens": 3, "stop_reason": "end_turn"}),
    ("LLMCallRecord", {"model": "m", "stop_reason": None}),
    ("ToolCallRecord", {"tool_call_id": "c", "name": "n", "arguments_json": "{}", "success": False}),
    (
        "ExecutionReport",
        {
            "run_id": "r",
            "status": "completed",
            "events": [{"id": "e", "run_id": "r", "name": "n", "created_at": TS}],
            "tool_calls": [{"tool_call_id": "c", "name": "n", "arguments_json": "{}", "success": True}],
            "llm_calls": [{"call_id": "l", "model": "m"}],
            "warnings": ["w"],
            "artifacts": ["a"],
            "attempt_ledger": {"run_id": "r", "declared_deliverables": [{"path": "a", "declared_at": TS}]},
        },
    ),
    ("ExecutionReport", {"run_id": "r", "status": "completed", "warnings": ["w"] * 201}),
    ("ExecutionReport", {"run_id": "r", "status": "completed", "artifacts": ["a"] * 500}),
    ("CompactionSourceRef", {"blob_ref": "b", "original_tokens": 10, "sha256": "s"}),
    ("ToolParameterSchema", {}),
    ("ToolParameterSchema", {"type": "array"}),
    ("ToolParameterSchema", {"properties": {"path": {"type": "string"}}, "required": ["path"], "additional_properties": False, "chunkable_content_mutation": True}),
    ("ToolDefinition", {"name": "Read", "description": "d", "parameters": {}}),
    ("ToolDefinition", {"name": "Read", "description": "d", "parameters": {}, "preconditions": ["Glob"], "path_fields": ["p"]}),
    ("ToolDefinition", {"name": "Read", "description": "d"}),
    ("SubagentTask", {"subagent_id": "s", "parent_run_id": "p", "task_prompt": "t", "expected_seconds": 3}),
    ("SubagentTask", {"subagent_id": "s", "parent_run_id": "p", "task_prompt": "t" * 12001}),
    ("DeliverableDeclaration", {"path": "a.md", "declared_at": TS}),
    (
        "DeliverableDeclaration",
        {
            "path": "a.md",
            "kind": "directory",
            "required": "no",
            "min_size_bytes": "10",
            "sha256_expected": SHA,
            "declared_by_agent": "x",
            "declared_at": TS,
            "summary": "s",
        },
    ),
    ("DeliverableDeclaration", {"path": ""}),
    ("DeliverableDeclaration", {"path": "a", "kind": "folder"}),
    ("DeliverableDeclaration", {"path": "a", "min_size_bytes": -1}),
    ("DeliverableDeclaration", {"path": "a", "sha256_expected": "A" * 64}),
    ("DeliverableDeclaration", {"path": "a", "summary": "x" * 401}),
    ("DeliverableDeclaration", {"path": "a", "unknown": 1}),
    ("VerificationRecord", {"when": TS, "deliverable_path": "a", "exists": True}),
    ("VerificationRecord", {"when": TS, "deliverable_path": "a", "exists": True, "size_bytes": 3, "content_hash": SHA, "valid_by_schema": False, "error": "e" * 500}),
    ("VerificationRecord", {"when": TS, "deliverable_path": "a", "exists": True, "error": "e" * 501}),
    ("AttemptRecord", {"agent_id": "a", "started_at": TS, "ended_at": TS, "iteration_count": 3, "self_reported_status": "success", "runtime_status": "failed_max_iter"}),
    ("AttemptRecord", {"agent_id": "a", "started_at": TS, "iteration_count": -1}),
    ("AttemptRecord", {"agent_id": "a", "started_at": TS, "runtime_status": "unknown"}),
    ("AttemptLedger", {"run_id": "r"}),
    ("AttemptLedger", {"run_id": "r", "declared_deliverables": [{"path": "a", "declared_at": TS}, {"path": "b", "declared_at": TS}, {"path": "a", "kind": "directory", "declared_at": TS}, {"x": 1}, {"path": ""}]}),
    ("AttemptLedger", {"run_id": "r", "declared_deliverables": {"k": {"path": "a", "declared_at": TS}}}),
    ("AttemptLedger", {"run_id": "r", "declared_deliverables": [{"path": "a", "bogus": 1}]}),
    ("AttemptLedger", {"run_id": ""}),
    ("AttemptLedger", {"run_id": "r", "extra": 1}),
    ("RequirementsManifest", {"revision": "1", "requirements": {"b": 1, "a": {"d": 2, "c": [{"z": 1, "y": 2}]}}}),
    ("ArtifactDeclaration", {"artifact_id": "a", "reference": "r", "media_type": "m", "size_bytes": 1, "digest": "d"}),
    ("ArtifactDeclaration", {"artifact_id": "a", "reference": "r", "media_type": "m", "size_bytes": -1, "digest": "d"}),
    ("CitationSpan", {"claim_id": "c", "evidence_record_id": "e", "start_offset": 1, "end_offset": 1}),
    ("CitationSpan", {"claim_id": "c", "evidence_record_id": "e", "start_offset": 2, "end_offset": 1}),
    ("RunTreeOrigin", ROOT),
    ("RunTreeOrigin", CHILD),
    ("RunTreeOrigin", {**ROOT, "depth": 1}),
    ("RunTreeOrigin", {**ROOT, "parent_run_id": "p"}),
    ("RunTreeOrigin", {**CHILD, "subagent_id": " s"}),
    ("RunTreeOrigin", {**CHILD, "parent_run_id": "c"}),
    ("RunTreeOrigin", {**CHILD, "depth": 0}),
    ("RunTreeOrigin", {**ROOT, "run_id": " r"}),
    ("RunTreeOrigin", {**ROOT, "depth": -1}),
    ("EvidenceRecord", RECORD),
    ("EvidenceRecord", {**RECORD, "origin": {**ROOT, "depth": 2}}),
    ("EvidenceProducerBinding", {"producer_id": "p", "producer_revision": "1"}),
    ("EvidenceProducerBinding", {"producer_id": "p ", "producer_revision": "1"}),
    ("ToolEvidenceContext", {}),
    ("ToolEvidenceContext", {"origin": CHILD, "producer_binding": {"producer_id": "p", "producer_revision": "1"}, "admission_deferred": 1}),
    ("InheritedEvidencePrefix", {"source_id": "s", "record_ids": ["a", "b"], "digest": "d"}),
    ("InheritedEvidencePrefix", {"source_id": "s", "record_ids": [], "digest": "d"}),
    ("InheritedEvidencePrefix", {"source_id": "s", "record_ids": ["a", "a"], "digest": "d"}),
    ("EvidenceLedger", {"ledger_id": "l", "attempt_owner": ROOT, "records": [RECORD]}),
    ("EvidenceLedger", {"ledger_id": "l", "attempt_owner": ROOT, "records": [RECORD, RECORD]}),
    ("EvidenceLedger", {"ledger_id": "l", "attempt_owner": ROOT, "records": [{**RECORD, "origin": {**ROOT, "root_run_id": "x", "run_id": "x"}}]}),
    ("EvidenceLedger", {"ledger_id": "l", "attempt_owner": ROOT, "records": [RECORD], "inherited": {"source_id": "s", "record_ids": ["e1"], "digest": "d"}}),
    ("EvidenceLedgerReference", {"ledger_id": "l", "digest": "d"}),
    ("VerificationFinding", {"code": "c", "severity": "high", "evidence_record_ids": ["e1"]}),
    ("VerificationResourceUse", {"tokens": 1, "duration_ms": 2, "cost_microunits": 3}),
    ("VerificationResourceUse", {"tokens": -1, "duration_ms": 2, "cost_microunits": 3}),
    ("VerificationCheckResult", {"check_id": "c", "revision": "1", "status": "pass", "severity": "info", "deterministic": True, "idempotent": False, "resource_use": {"tokens": 1, "duration_ms": 2, "cost_microunits": 3}}),
    ("VerificationCheckResult", {"check_id": "c", "revision": "1", "status": "pass", "severity": "info", "deterministic": 1, "idempotent": False, "resource_use": {"tokens": 1, "duration_ms": 2, "cost_microunits": 3}}),
    ("VerificationLifecycle", {}),
    ("VerificationLifecycle", {"state": "failed", "restore_error": "x"}),
    ("VerificationLifecycle", {"state": "executing", "restore_error": "x"}),
    ("VerificationLifecycle", {"state": "candidate_ready"}),
    ("VerificationLifecycle", {"state": "executing", "ledger": {"ledger_id": "l", "attempt_owner": ROOT}}),
    ("VerificationLifecycle", {"state": "released", "bogus": 1}),
]

MSG = {"role": "system", "content_blocks": [{"text": "sys"}], "created_at": TS}
MV = {"sha256": "s", "byte_length": 2, "inline": "[]"}
MODEL_CASES += [
    ("ProviderFailure", {"reason": "rate_limit", "retryable": True, "retry_after_seconds": "2.5", "provider_message": "slow"}),
    ("ProviderFailure", {"reason": "rate_limit", "retryable": True, "retry_after_seconds": -1}),
    ("ProviderFailure", {"reason": "nope", "retryable": True}),
    ("ProviderFailure", {"reason": "timeout", "retryable": False, "extra": 1}),
    ("LLMObservabilityContext", {"tenant_id": "t", "cache_key": "k"}),
    ("LLMRequest", {"model": "m", "messages": [MSG]}),
    (
        "LLMRequest",
        {
            "model": "m",
            "messages": [MSG, {"role": "user", "content_blocks": [{"text": "q"}], "created_at": TS}],
            "tools": [{"name": "Read", "description": "d", "parameters": {}}],
            "max_tokens": "100",
            "temperature": 0.5,
            "extra": {"a": 1},
            "observability": {"run_id": "r"},
        },
    ),
    ("LLMRequest", {"model": "m"}),
    ("LLMRequest", {"model": "m", "messages": [MSG], "close_finished_tool_calls_after": 4}),
    ("LLMRequest", {"model": "m", "messages": [MSG], "close_finished_tool_calls_after": "0"}),
    ("LLMRequest", {"model": "m", "messages": [MSG], "close_finished_tool_calls_after": None}),
    ("LLMRequest", {"model": "m", "messages": [MSG], "close_finished_tool_calls_after": -1}),
    ("LLMResponseUsage", {"input_tokens": 3, "cached_tokens": 1, "response_cost_usd": 0.25}),
    ("LLMStreamEvent", {"name": "message_stop"}),
    ("ProviderDelta", {"kind": "text", "content": "hi"}),
    (
        "ProviderDelta",
        {
            "kind": "tool_use_stop",
            "tool_call_id": "c",
            "tool_input_final": {"a": 1},
            "finish_reason": "length",
            "is_block_end": 1,
            "truncated_by_output_cap": True,
            "args_partial_truncated": "true",
            "reasoning_items": [{"id": "r"}],
        },
    ),
    ("ProviderDelta", {"kind": "thinking", "content": "done.", "answer_follows": True}),
    ("ProviderDelta", {"kind": "thinking", "content": "done.", "answer_follows": "true"}),
    ("ProviderDelta", {"kind": "finish", "finish_reason": "done"}),
    ("ProviderDelta", {"kind": "nope"}),
    ("LLMResponse", {"message": {"role": "assistant", "created_at": TS}, "stop_reason": "end_turn"}),
    ("VisionSupport", {"images": True, "max_images": 4}),
    ("VisionSupport", {"max_images": -1}),
    ("HookResult", {}),
    ("HookResult", {"action": "deny", "reason": "r", "modifications": {"a": 1}, "raw_results": [{"x": 1}]}),
    ("HookResult", {"action": "block"}),
    ("HookSpec", {"id": "h", "tenant_id": "t", "event": "pre_tool_use", "executor": "http"}),
    ("HookSpec", {"id": "h", "tenant_id": "t", "event": "pre_tool_use", "executor": "judge", "priority": "5", "failure_mode": "fail_run", "enabled": 0, "bundled": True, "name": "n"}),
    ("HookSpec", {"id": "h", "tenant_id": "t", "event": "nowhere", "executor": "http"}),
    ("HookInvocation", {"hook_id": "h", "hook_event": "turn_end", "outcome": "timeout", "duration_ms": 5}),
    ("LifecycleScope", {"tenant_id": "t"}),
    ("LifecycleContext", {"point": "run_start", "payload": {"a": [1]}}),
    ("LifecycleDecision", {"verdict": "require_approval", "approval_token": "t", "replacement": {"a": 1}}),
    ("LifecycleFailure", {"owner": "o", "point": "turn_end", "kind": "around", "error": "e", "isolated": False}),
    ("LifecycleOutcome", {"verdict": "deny", "failures": [{"owner": "o", "point": "turn_end", "kind": "observe", "error": "e", "isolated": True}]}),
    ("RunCause", {"kind": "llm_timeout", "failure": {"reason": "timeout", "retryable": True}}),
    ("RunCause", {"kind": "x", "other": 1}),
    ("ResilienceDecision", {"error_class": "rate_limited", "action": "backoff_and_retry", "backoff_seconds": 2}),
    ("ResilienceDecision", {"error_class": "rate_limited", "action": "retry", "backoff_seconds": -0.5}),
    ("RetryBudgetState", {"tokens": 5, "max_tokens": 10, "token_ratio": 0.1, "suppress_below_ratio": 0.5}),
    ("RetryBudgetState", {"tokens": 5, "max_tokens": 0, "token_ratio": 0.1, "suppress_below_ratio": 0.5}),
    ("RetryBudgetState", {"tokens": 5, "max_tokens": 10, "token_ratio": 0.1, "suppress_below_ratio": 1.5}),
    ("TransportCallSpec", {}),
    ("TransportCallSpec", {"host_key": "h", "timeout_ms": -1}),
    ("ToolInvocationRecord", {"invocation_id": "i", "tenant_id": "t", "run_id": "r", "tool_call_id": "c", "tool_name": "n", "arguments_digest": "d"}),
    ("ToolInvocationRecord", {"invocation_id": "i", "tenant_id": "t", "run_id": "r", "tool_call_id": "c", "tool_name": "n", "arguments_digest": "d", "state": "finished", "outcome": {"ok": True}}),
    ("StepSettings", {"turn_id": "t", "model": "m"}),
    ("StepSettings", {"turn_id": "t", "model": "m", "thinking_enabled": "on", "max_output_tokens": 5, "tool_timeout_seconds": 3, "changed": ["model"]}),
    ("ManifestValue", MV),
    (
        "RequestManifest",
        {
            "attempt_id": "a",
            "model": "m",
            "system_prompt": MV,
            "messages": MV,
            "tools": MV,
            "extra": MV,
            "max_tokens": 5,
            "temperature": None,
            "tool_count": 0,
            "message_count": 0,
            "constants_sha256": "c",
            "request_sha256": "r",
            "identity": {"run_id": "r", "session_id": None},
        },
    ),
    ("RequestManifest", {"attempt_id": "a", "model": "m"}),
    ("ToolVisibilityPolicy", {"visible": ["b", "a"], "blocked": ["c"], "forced_pinned": ["z"]}),
    ("ToolGroup", {"name": "g"}),
    ("ToolGroup", {"name": "g", "load": "never"}),
]


LEDGER_FOR_DIGEST = {"ledger_id": "l", "attempt_owner": ROOT, "records": [RECORD]}


def _bundle(ledger: evidence.EvidenceLedger, **extra: Any) -> dict[str, Any]:
    return {
        "candidate_id": "cand",
        "run_id": "r",
        "generation_attempt": 0,
        "content_blocks": [{"text": "answer"}, {"blob_ref": "img"}],
        "requirements": {"revision": "1"},
        "evidence_ledger": {"ledger_id": ledger.ledger_id, "digest": ledger.digest},
        "citations": [{"claim_id": "c", "evidence_record_id": "e1", "start_offset": 0, "end_offset": 3}],
        "delivery_mode": "inline",
        "reader_capabilities": ["b", "a", "b"],
        **extra,
    }


def _lifecycle_cases() -> list[tuple[str, Any]]:
    ledger = evidence.EvidenceLedger.model_validate(LEDGER_FOR_DIGEST)
    bundle = _bundle(ledger)
    report = {
        "report_id": "rep",
        "candidate_id": "cand",
        "profile_id": "p",
        "profile_revision": "1",
        "results": [
            {
                "check_id": "c",
                "revision": "1",
                "status": "fail",
                "severity": "high",
                "findings": [{"code": "x", "severity": "low", "evidence_record_ids": ["e1"]}],
                "deterministic": True,
                "idempotent": True,
                "resource_use": {"tokens": 0, "duration_ms": 0, "cost_microunits": 0},
            }
        ],
        "decision": "warn",
    }
    return [
        ("CandidateBundle", bundle),
        ("CandidateBundle", _bundle(ledger, content_blocks=[], artifacts=[], content_reference="")),
        ("CandidateBundle", _bundle(ledger, content_blocks=[{"text": "x", "visibility": "debug"}])),
        ("CandidateBundle", _bundle(ledger, generation_attempt=-1)),
        ("VerificationReport", report),
        ("VerificationLifecycle", {"state": "candidate_ready", "ledger": LEDGER_FOR_DIGEST, "candidate": bundle}),
        ("VerificationLifecycle", {"state": "warned", "ledger": LEDGER_FOR_DIGEST, "candidate": bundle, "report": report}),
        ("VerificationLifecycle", {"state": "released", "ledger": LEDGER_FOR_DIGEST, "candidate": bundle, "report": report}),
        ("VerificationLifecycle", {"state": "verifying", "ledger": LEDGER_FOR_DIGEST, "candidate": bundle, "report": report}),
        (
            "VerificationLifecycle",
            {"state": "candidate_ready", "ledger": LEDGER_FOR_DIGEST, "candidate": {**bundle, "evidence_ledger": {"ledger_id": "l", "digest": "wrong"}}},
        ),
        (
            "VerificationLifecycle",
            {"state": "candidate_ready", "ledger": LEDGER_FOR_DIGEST, "candidate": {**bundle, "citations": [{"claim_id": "c", "evidence_record_id": "nope", "start_offset": 0, "end_offset": 0}]}},
        ),
        (
            "CandidateReleasedProjection",
            {
                "candidate_id": "cand",
                "report_id": "rep",
                "decision": "warn",
                "content_blocks": [{"text": "a"}],
                "evidence_ledger": {"ledger_id": "l", "digest": "d"},
                "delivery_mode": "both",
            },
        ),
        (
            "CandidateReleasedProjection",
            {"candidate_id": "cand", "report_id": "rep", "decision": "block", "evidence_ledger": {"ledger_id": "l", "digest": "d"}, "delivery_mode": "both"},
        ),
    ]


# Fields that hold a set: Python iterates a set of strings in an order that
# changes from process to process, so the golden keeps them sorted.
SET_FIELDS = frozenset({"reader_capabilities", "visible", "blocked", "pinned", "forced_pinned"})


def _sorted_sets(value: Any) -> Any:
    if isinstance(value, dict):
        return {
            key: sorted(item) if key in SET_FIELDS and isinstance(item, list) else _sorted_sets(item)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [_sorted_sets(item) for item in value]
    return value


def _error(exc: ValidationError) -> dict[str, Any]:
    first = exc.errors()[0]
    return {"ok": False, "error_type": first["type"], "msg": first["msg"]}


def _model_case(model: str, raw: Any) -> dict[str, Any]:
    cls = SCALARS.get(model) or MODELS[model]
    text = json.dumps({"value": raw} if model in SCALARS else raw)
    case: dict[str, Any] = {"kind": "model", "model": model, "input": raw}
    try:
        value = cls.model_validate_json(text)
    except ValidationError as exc:
        case.update(_error(exc))
        return case
    dump = _sorted_sets(json.loads(value.model_dump_json()))
    if model in SCALARS:
        dump = dump["value"]
    else:
        # A field the input did not set and a factory filled.
        dump = {
            key: (GENERATED[model][key] if model in GENERATED and key in GENERATED[model] and key not in raw else item)
            for key, item in dump.items()
        }
    case.update({"ok": True, "dump": dump})
    return case


def _call_cases() -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    ledger = evidence.EvidenceLedger.model_validate(LEDGER_FOR_DIGEST)
    out.append({"kind": "call", "call": "EvidenceLedger.digest", "input": LEDGER_FOR_DIGEST, "result": ledger.digest})
    with_inherited = {**LEDGER_FOR_DIGEST, "records": [], "inherited": {"source_id": "s", "record_ids": ["x\u00e9"], "digest": "d"}}
    out.append(
        {
            "kind": "call",
            "call": "EvidenceLedger.digest",
            "input": with_inherited,
            "result": evidence.EvidenceLedger.model_validate(with_inherited).digest,
        }
    )
    for kind in [None, "", 0, 1, "soft_stop", "longfile_continue", "nope", [], [0], {"a": 1}, True, False, 0.0]:
        out.append(
            {"kind": "call", "call": "synthetic_recovery_origin", "input": kind, "result": types.synthetic_recovery_origin(kind).value}
        )
    states = list(evidence.VerificationState)
    for source in states:
        for target in states:
            try:
                evidence.assert_verification_transition(source, target)
                legal = True
            except evidence.InvalidVerificationTransitionError:
                legal = False
            out.append({"kind": "call", "call": "assert_verification_transition", "input": [source.value, target.value], "result": legal})
    ledgers: list[dict[str, Any]] = [
        {"run_id": "r"},
        {"run_id": "r", "declared_deliverables": [{"path": "a", "declared_at": TS}]},
        {
            "run_id": "r",
            "declared_deliverables": [{"path": "a", "declared_at": TS}],
            "verifications": [{"when": TS, "deliverable_path": "a", "exists": True}],
        },
        {
            "run_id": "r",
            "declared_deliverables": [{"path": "a", "declared_at": TS}],
            "verifications": [{"when": TS, "deliverable_path": "a", "exists": True, "valid_by_schema": False}],
        },
        {
            "run_id": "r",
            "declared_deliverables": [{"path": "a", "required": False, "declared_at": TS}],
            "verifications": [{"when": TS, "deliverable_path": "a", "exists": True}],
        },
        {
            "run_id": "r",
            "declared_deliverables": [{"path": "a", "required": False, "declared_at": TS}],
        },
        {
            "run_id": "r",
            "declared_deliverables": [{"path": "a", "declared_at": TS}, {"path": "b", "required": False, "declared_at": TS}],
            "attempts": [{"agent_id": "x", "started_at": TS, "self_reported_status": "success"}],
            "verifications": [{"when": TS, "deliverable_path": "b", "exists": True}],
        },
        {
            "run_id": "r",
            "declared_deliverables": [{"path": "a", "declared_at": TS}],
            "verifications": [
                {"when": TS, "deliverable_path": "a", "exists": True},
                {"when": TS, "deliverable_path": "a", "exists": False},
            ],
        },
    ]
    for raw in ledgers:
        ledger_model = attempt_ledger.AttemptLedger.model_validate_json(json.dumps(raw))
        out.append(
            {
                "kind": "call",
                "call": "AttemptLedger.compute_outcome",
                "input": raw,
                "result": [ledger_model.compute_outcome(), ledger_model.unresolved_required_count()],
            }
        )
    out.extend(_more_call_cases())
    return out


def _call(call: str, raw: Any, fn: Any) -> dict[str, Any]:
    try:
        return {"kind": "call", "call": call, "input": raw, "result": fn()}
    except (ValueError, KeyError) as exc:
        return {"kind": "call", "call": call, "input": raw, "error": str(exc)}


def _more_call_cases() -> list[dict[str, Any]]:
    from types import SimpleNamespace

    out: list[dict[str, Any]] = []
    bounds = {
        "budget_max_attempts": 5,
        "budget_max_seconds": 100.0,
        "overflow_redrive_max_attempts": 1,
        "redrive_backoff_base_seconds": 2.0,
        "redrive_backoff_max_seconds": 30.0,
    }
    rc = SimpleNamespace(
        recovery_budget_max_attempts=bounds["budget_max_attempts"],
        recovery_budget_max_seconds=bounds["budget_max_seconds"],
        recovery_overflow_redrive_max_attempts=bounds["overflow_redrive_max_attempts"],
        recovery_redrive_backoff_base_seconds=bounds["redrive_backoff_base_seconds"],
        recovery_redrive_backoff_max_seconds=bounds["redrive_backoff_max_seconds"],
    )
    budgets = [
        {"max_attempts": 5, "max_seconds": 100.0, "attempts": 0, "by_kind": {}, "started_at": None},
        {"max_attempts": 5, "max_seconds": 100.0, "attempts": 2, "by_kind": {"redrive": 2}, "started_at": 1000.0},
        {"max_attempts": 5, "max_seconds": 100.0, "attempts": 5, "by_kind": {"redrive": 5}, "started_at": 1000.0},
        {"max_attempts": 5, "max_seconds": 100.0, "attempts": 1, "by_kind": {"overflow_redrive": 1}, "started_at": 1000.0},
        {"max_attempts": None, "max_seconds": 10.0, "attempts": 4, "by_kind": {"redrive": 4}, "started_at": 1000.0},
    ]
    causes = [
        None,
        {"kind": "llm_timeout"},
        {"kind": "llm_context_window_exceeded"},
        {"kind": "other"},
        {"kind": "x", "failure": {"reason": "rate_limit", "retryable": True, "retry_after_seconds": 40}},
        {"kind": "x", "failure": {"reason": "rate_limit", "retryable": False}},
        {"kind": "x", "failure": {"reason": "auth", "retryable": True}},
        {"kind": "x", "failure": {"reason": "context_overflow", "retryable": False}},
    ]
    for outcome_value in ("failed", "completed"):
        for budget in budgets:
            for cause in causes:
                raw = {"outcome": outcome_value, "cause": cause, "budget": budget, "bounds": bounds, "now": 1005.0}
                restored = recovery.RecoveryBudget.from_dict(budget)
                out.append(
                    _call(
                        "recoverable_after",
                        raw,
                        lambda restored=restored, cause=cause, outcome_value=outcome_value: recovery.recoverable_after(
                            outcome.RunOutcome(outcome_value),
                            None if cause is None else outcome.RunCause.model_validate(cause),
                            restored,
                            rc,
                            now=1005.0,
                        ),
                    )
                )
    for payload in [
        None,
        [],
        {},
        {"max_attempts": True, "max_seconds": "5", "attempts": -1, "by_kind": {"a": 1, "b": -2, "c": 1.5, "d": True}, "started_at": 3},
        {"max_attempts": 2, "max_seconds": 1.5, "attempts": 1, "by_kind": [], "started_at": None},
    ]:
        out.append(
            _call(
                "RecoveryBudget.from_dict",
                payload,
                lambda payload=payload: None
                if (budget := recovery.RecoveryBudget.from_dict(payload)) is None
                else budget.to_dict(),
            )
        )
    pending = [
        {"interrupt_id": "i1", "kind": "approval", "tool_call_id": "c1", "tool_name": "Bash", "payload": {"cmd": "ls"}, "created_at_ms": 10, "expires_at_ms": 100},
        {"interrupt_id": "i2", "kind": "question", "tool_call_id": "c2"},
    ]
    for payload in [None, pending, "x", [1], [{"kind": "nope", "interrupt_id": "i", "tool_call_id": "c"}], [{"kind": "approval", "tool_call_id": "c"}], [{"kind": "approval", "interrupt_id": "i"}], [{"kind": "approval", "interrupt_id": "i", "tool_call_id": "c", "created_at_ms": True, "expires_at_ms": 5.0, "tool_name": 3}]]:
        out.append(
            _call(
                "deserialise_interrupts",
                payload,
                lambda payload=payload: interrupt.serialise_interrupts(interrupt.deserialise_interrupts(payload)),
            )
        )
    parsed = interrupt.deserialise_interrupts(pending)
    resolution_maps = [
        {"i1": {"interrupt_id": "i1", "decision": "approve"}, "i2": {"interrupt_id": "i2", "decision": "answer", "answer": "yes"}},
        {"i1": {"interrupt_id": "i1", "decision": "approve"}},
        {"i1": {"interrupt_id": "i2", "decision": "approve"}},
        {"i9": {"interrupt_id": "i9", "decision": "approve"}},
        {"i1": {"interrupt_id": "i1", "decision": "answer", "answer": "x"}},
        {"i2": {"interrupt_id": "i2", "decision": "answer", "answer": "  "}},
        {"i1": {"interrupt_id": "i1", "decision": "deny", "updated_input": {"a": 1}}},
        {"i1": {"interrupt_id": "i1", "decision": "approve", "updated_input": {"a": 1}}, "i2": {"interrupt_id": "i2", "decision": "abandon"}},
    ]
    for allow_partial in (False, True):
        for now_ms in (None, 200):
            for mapping in resolution_maps:
                raw = {"pending": pending, "resolutions": mapping, "allow_partial": allow_partial, "now_ms": now_ms}
                out.append(
                    _call(
                        "plan_resolution",
                        raw,
                        lambda mapping=mapping, allow_partial=allow_partial, now_ms=now_ms: [
                            [item.interrupt_id, resolution.to_dict()]
                            for item, resolution in interrupt.plan_resolution(
                                parsed,
                                {key: interrupt.InterruptResolution.from_dict(value) for key, value in mapping.items()},
                                allow_partial=allow_partial,
                                now_ms=now_ms,
                            )
                        ],
                    )
                )
    step_values = [
        {"turn_id": "t1", "model": "m", "provider_rung": 0, "tool_count": 3, "tool_timeout_seconds": 30.0, "reasoning_effort": "h\u00f6ch"},
        {"turn_id": "t1", "model": "m", "provider_rung": 1, "tool_count": 3, "tool_timeout_seconds": 30.5, "attempt": 9, "digest": "x"},
        {"turn_id": "t2", "model": "m2", "max_output_tokens": 100, "thinking_enabled": True},
    ]
    previous = None
    for values in step_values:
        settled = step_settings.settle_step_settings(values, previous=previous)
        out.append(
            {
                "kind": "call",
                "call": "settle_step_settings",
                "input": {"values": values, "previous": None if previous is None else json.loads(previous.model_dump_json())},
                "result": json.loads(settled.model_dump_json()),
            }
        )
        previous = settled
    request_inputs = [
        {"model": "m", "messages": [{"role": "system", "content_blocks": [{"text": "sys \u00e9"}], "created_at": TS, "metadata": {"x": 1}}, {"role": "user", "content_blocks": [{"text": "q"}], "created_at": TS}], "tools": [{"name": "Read", "description": "d", "parameters": {"properties": {"p": {"type": "string"}}}}], "max_tokens": 50, "temperature": 0.2, "extra": {"b": 1, "a": [1.5, True, None]}, "observability": {"run_id": "r", "tenant_id": "t"}},
        {"model": "m", "messages": []},
    ]
    for raw in request_inputs:
        for inline_max in (0, 60, 100000):
            request = llm.LLMRequest.model_validate_json(json.dumps(raw))
            manifest, bodies = observability.build_request_manifest(
                request=request,
                attempt_scope="run/1",
                constants_sha256="c" * 64,
                inline_value_max_bytes=inline_max,
                provider_chain_position=1,
                provider_chain_model="pm",
            )
            out.append(
                {
                    "kind": "call",
                    "call": "build_request_manifest",
                    "input": {"request": raw, "inline_value_max_bytes": inline_max},
                    "result": {
                        "manifest": json.loads(manifest.model_dump_json()),
                        "manifest_id": manifest.manifest_id,
                        "bodies": {key: value.decode("utf-8") for key, value in bodies.items()},
                    },
                }
            )
    for reference in [{"manifest_schema_version": 1}, {}, {"manifest_schema_version": True}, {"manifest_schema_version": 2}, {"manifest_schema_version": 1.0}, []]:
        out.append(
            _call("read_manifest_schema_version", reference, lambda reference=reference: observability.read_manifest_schema_version(reference))
        )
    for name, payload in [
        ("tool_surface_advertised", {"tools": [{"name": "b"}, {"name": "a", "x": "\u00e9"}], "tool_surface_described": False}),
        ("tool_surface_advertised", {"tools": {"a": 1}, "tool_surface_digest": "given"}),
        ("tool_surface_advertised", {"tools": "x", "tool_surface_digest": ""}),
        ("tool_surface_advertised", {"other": 1}),
        ("other_event", {"tools": [1]}),
    ]:
        raw = {"name": name, "payload": payload}
        out.append(
            _call(
                "payload_by_reference",
                raw,
                lambda name=name, payload=payload: None
                if (ref := events.payload_by_reference(name, payload)) is None
                else {"payload": ref.payload, "field": ref.field, "digest": ref.digest, "value": ref.value, "complete": ref.complete},
            )
        )
    for name in ["content_block_delta", "turn_end"]:
        out.append(_call("event_durability", name, lambda name=name: events.event_durability(name).value))
    for rankings, limit, constant in [([["a", "b", "c"], ["c", "a"]], 3, 60), ([["a", "a", "b"], ["b"]], 5, 1), ([["x"]], 0, 60), ([["b", "a"], ["a", "b"]], 2, 60)]:
        raw = {"rankings": rankings, "limit": limit, "rank_constant": constant}
        out.append(
            _call(
                "reciprocal_rank_fusion",
                raw,
                lambda rankings=rankings, limit=limit, constant=constant: tool_retrieval.reciprocal_rank_fusion(rankings, limit=limit, rank_constant=constant),
            )
        )
    for raw in [
        {"name": "g", "description": "d", "dynamic": True, "prefix": "mcp_", "load": "lazy", "instructions": "  rules  "},
        {"name": "", "description": "d"},
        {"name": "g", "description": "d", "load": "never"},
        {"name": "g", "description": "d", "instructions": "x" * 8001},
        {"name": "g", "description": "d", "instructions": " " + "x" * 8000 + " "},
    ]:
        out.append(
            _call(
                "make_tool_group",
                raw,
                lambda raw=raw: tool_registry.make_tool_group(
                    raw["name"], raw["description"], dynamic=raw.get("dynamic", False), prefix=raw.get("prefix"), load=raw.get("load", "auto"), instructions=raw.get("instructions", "")
                ).model_dump(mode="json"),
            )
        )
    policy = {"visible": ["a"], "blocked": ["b"], "pinned": ["p"], "forced_pinned": ["f"]}
    for name in ["a", "b", "p", "f", "z"]:
        for chosen in (None, policy, {"blocked": ["b"]}):
            raw = {"policy": chosen, "name": name}
            out.append(
                _call(
                    "policy_admits",
                    raw,
                    lambda chosen=chosen, name=name: tool_registry.policy_admits(
                        None if chosen is None else tool_registry.ToolVisibilityPolicy.model_validate(chosen), name
                    ),
                )
            )
    groups = [{"name": "mcp", "prefix": "mcp_"}, {"name": "mcp_git", "prefix": "mcp_git_"}, {"name": "plain"}]
    for name, explicit in [("mcp_git_log", None), ("mcp_x", None), ("other", None), ("mcp_x", "custom"), ("mcp_x", "")]:
        raw = {"name": name, "explicit": explicit, "groups": groups}
        tool = SimpleNamespace(name=name, tool_group=explicit if explicit is not None else "")
        out.append(
            _call(
                "tool_group_of",
                raw,
                lambda tool=tool: tool_registry.tool_group_of(tool, [tool_registry.ToolGroup.model_validate(group) for group in groups]),
            )
        )
    for group, instructions, mark in [("git", "  do x \n", ""), ("git", "y", "m1")]:
        out.append(
            _call("group_rules_text", [group, instructions, mark], lambda g=group, i=instructions, m=mark: tool_registry.group_rules_text(g, i, m))
        )
    for context in [{}, {"run_id": "r"}, {"run_id": "r", "session_id": "s"}, {"run_id": "r", "session_id": "", "cache_key": "k"}, {"cache_key": ""}]:
        out.append(
            _call("routing_key", context, lambda context=context: llm.LLMObservabilityContext.model_validate(context).routing_key())
        )
    for retryable, verdict in [
        (True, {"reason": "rate_limit", "retry_after_seconds": "3"}),
        (True, {"reason": "auth"}),
        (False, {"reason": "weird", "retryable": True, "should_fallback": 1, "provider_message": 5}),
        (True, {"reason": None}),
        (True, {"reason": "timeout", "retryable": "yes", "retry_after_seconds": -2}),
    ]:
        raw = {"retryable": retryable, "verdict": verdict}

        class _Error(Exception):
            pass

        error = _Error("boom")
        error.retryable = retryable  # type: ignore[attr-defined]
        error.classified = SimpleNamespace(**verdict)  # type: ignore[attr-defined]
        out.append(
            _call(
                "lift_verdict",
                raw,
                lambda error=error: None if (failure := llm.provider_failure_of(error)) is None else json.loads(failure.model_dump_json()),
            )
        )
    return out


def main() -> int:
    out = Path(sys.argv[sys.argv.index("--out") + 1]) if "--out" in sys.argv else OUT
    lines: list[dict[str, Any]] = []
    for model, inputs in (("datetime", DATETIME_INPUTS), ("int", INT_INPUTS), ("float", FLOAT_INPUTS), ("bool", BOOL_INPUTS)):
        lines.extend(_model_case(model, raw) for raw in inputs)
    lines.extend(_model_case(model, raw) for model, raw in MODEL_CASES + _lifecycle_cases())
    lines.extend(_call_cases())
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w", encoding="utf-8") as handle:
        for line in lines:
            handle.write(json.dumps(line, ensure_ascii=False, allow_nan=False) + "\n")
    print(f"{len(lines)} cases -> {out}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
