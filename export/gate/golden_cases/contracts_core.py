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
from datetime import datetime
from pathlib import Path
from typing import Any

from pydantic import BaseModel, ValidationError

from protocore.contracts import attempt_ledger, evidence, types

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
    return out


def main() -> int:
    lines: list[dict[str, Any]] = []
    for model, inputs in (("datetime", DATETIME_INPUTS), ("int", INT_INPUTS), ("float", FLOAT_INPUTS), ("bool", BOOL_INPUTS)):
        lines.extend(_model_case(model, raw) for raw in inputs)
    lines.extend(_model_case(model, raw) for model, raw in MODEL_CASES + _lifecycle_cases())
    lines.extend(_call_cases())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    with OUT.open("w", encoding="utf-8") as handle:
        for line in lines:
            handle.write(json.dumps(line, ensure_ascii=False, allow_nan=False) + "\n")
    print(f"{len(lines)} cases -> {OUT}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
