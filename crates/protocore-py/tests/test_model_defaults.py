# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a field left out gives, on every model of the facade, against the pin.

Two scans run as one program in a child interpreter of the pin (the pinned
checkout first on ``sys.path``) and of the wheel, and their answers are
compared:

- **declarations**: every model class of every module the pin has (a model
  the wheel does not build yet is a stand-in and is left out), every
  field: ``is_required()``, ``get_default()``, whether there is a
  ``default_factory``, what it builds and whether it takes the validated data;
- **instances**: every model the extension builds natively, constructed with
  only its required fields, every field left out: the value read, its truth,
  and ``model_dump()`` in both modes.

A value a factory builds anew each time (an id, a timestamp) is compared by
its type; anything else by its ``repr``. A native model with no sample input
in ``SAMPLES`` below fails the scan, so a new one cannot go unchecked.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


SCAN = r'''
import importlib, json, sys, time, warnings
from pathlib import Path

pin, side = Path(sys.argv[1]), sys.argv[2]
if side == "pin":
    sys.path.insert(0, str(pin))
warnings.simplefilter("ignore")

from protocore.runtime.events.types import EventType

STAMP = "2026-01-01T00:00:00Z"

SAMPLES = {
    "protocore.contracts.memory.ScopeRef": lambda: dict(scope="user"),
    "protocore.contracts.memory.MemoryProvenance": lambda: dict(),
    "protocore.contracts.memory.MemoryRecord": lambda: dict(id="i", tenant_id="t", scope="user", text="x", created_at=STAMP, updated_at=STAMP),
    "protocore.contracts.memory.MemoryWriteResult": lambda: dict(record=dict(id="i", tenant_id="t", scope="user", text="x", created_at=STAMP, updated_at=STAMP), decision="created"),
    "protocore.contracts.memory.MemoryHit": lambda: dict(record=dict(id="i", tenant_id="t", scope="user", text="x", created_at=STAMP, updated_at=STAMP), score=1.0),
    "protocore.contracts.memory.MemoryWriteRequest": lambda: dict(tenant_id="t", scope="user", scope_key="k", text="x", kind="fact", kind_given=True),
    "protocore.contracts.memory.MemoryWriteVerdict": lambda: dict(),
    "protocore.contracts.workspace.WorkspaceScopeRef": lambda: dict(scope="task", scope_key="k"),
    "protocore.contracts.workspace.WorkspaceUnit": lambda: dict(id="i", tenant_id="t", scope="task", scope_key="k", path="p", size_bytes=0, sha256="x", created_at=STAMP, updated_at=STAMP),
    "protocore.contracts.workspace.WorkspaceWriteOutcome": lambda: dict(unit=dict(id="i", tenant_id="t", scope="task", scope_key="k", path="p", size_bytes=0, sha256="x", created_at=STAMP, updated_at=STAMP), decision="created"),
    "protocore.contracts.workspace.WorkspaceHit": lambda: dict(unit=dict(id="i", tenant_id="t", scope="task", scope_key="k", path="p", size_bytes=0, sha256="x", created_at=STAMP, updated_at=STAMP), score=1.0),
    "protocore.contracts.search.IndexDoc": lambda: dict(doc_id="d", tenant_id="t"),
    "protocore.contracts.search.Hit": lambda: dict(doc_id="d", score=1.0),
    "protocore.contracts.skills.SkillIndexEntry": lambda: dict(id="i", name="n", description="d"),
    "protocore.contracts.skills.SkillBundle": lambda: dict(manifest=dict(id="i", name="n", description="d"), body="b"),
    "protocore.contracts.skills.SkillUpsertInput": lambda: dict(name="n", description="d", body_md="b"),
    "protocore.contracts.skills.SkillFileRef": lambda: dict(path="p", size_bytes=0, mime_type="m", content_hash="h"),
    "protocore.runtime.events.envelope.TurnEvent": lambda: dict(type=next(iter(EventType)), run_id="r"),
    "protocore.contracts.config.ConstantSpec": lambda: dict(name="n", kind="int", group="g", owner="o"),
    "protocore.contracts.config.InvariantViolation": lambda: dict(key="k", fields=("a", "b"), message="m"),
    "protocore.contracts.config._Invariant": lambda: dict(key="k", fields=("a", "b"), message="m"),
    "protocore.contracts.config.GroupInvariant": lambda: dict(key="k", fields=("a", "b"), message="m"),
    "protocore.contracts.config.CrossGroupInvariant": lambda: dict(
        key="k", fields=("a", "b"), message="m", groups=("g", "h")),
    "protocore.contracts.config.ConstantGroup": lambda: dict(key="k", owner="o"),
    "protocore.contracts.config.SpecOverlay": lambda: {},
    "protocore.contracts.runtime_constants.LoopConstants": lambda: {},
    "protocore.contracts.types.TextBlock": lambda: dict(text="t"),
    "protocore.contracts.types.ThinkingBlock": lambda: dict(text="t"),
    "protocore.contracts.types.ImageRefBlock": lambda: dict(blob_ref="b"),
    "protocore.contracts.types.ToolResultImage": lambda: dict(blob_ref="b"),
    "protocore.contracts.types.ToolUseBlock": lambda: dict(tool_call_id="c", name="n", arguments_json="{}"),
    "protocore.contracts.types.ToolResultBlock": lambda: dict(tool_call_id="c", content="x"),
    "protocore.contracts.types.Message": lambda: dict(role="user"),
    "protocore.contracts.types.ToolCall": lambda: dict(name="n"),
    "protocore.contracts.types.ToolResult": lambda: dict(tool_call_id="c", content="x"),
    "protocore.contracts.types.ToolPrecondition": lambda: dict(tool="t"),
    "protocore.contracts.types.Event": lambda: dict(run_id="r", name="n"),
    "protocore.contracts.types.Run": lambda: dict(id="i", tenant_id="t", session_id="s"),
    "protocore.contracts.types.RunState": lambda: dict(run_id="r", tenant_id="t", status="running"),
    "protocore.contracts.types.Session": lambda: dict(id="i", tenant_id="t"),
    "protocore.contracts.types.Todo": lambda: dict(content="c"),
    "protocore.contracts.types.SkillManifest": lambda: dict(id="i", name="n", description="d"),
    "protocore.contracts.types.SubagentDef": lambda: dict(id="i", tenant_id="t", name="n", description="d", system_prompt="p"),
    "protocore.contracts.types.SubagentResult": lambda: dict(subagent_id="s", parent_run_id="p", output="o", success=True),
    "protocore.contracts.types.BlobMetadata": lambda: dict(ref="r", tenant_id="t", content_type="c", size_bytes=1, sha256="s"),
    "protocore.contracts.types.AgentEnvelope": lambda: dict(kind="task", payload="p"),
    "protocore.contracts.types.LLMCallRecord": lambda: dict(model="m"),
    "protocore.contracts.types.ToolCallRecord": lambda: dict(tool_call_id="c", name="n", arguments_json="{}", success=True),
    "protocore.contracts.types.ExecutionReport": lambda: dict(run_id="r", status="running"),
    "protocore.contracts.types.CompactionSourceRef": lambda: dict(blob_ref="b", original_tokens=1, sha256="s"),
    "protocore.contracts.types.ToolParameterSchema": lambda: {},
    "protocore.contracts.types.ToolDefinition": lambda: dict(name="n", description="d", parameters={}),
    "protocore.contracts.types.SubagentTask": lambda: dict(subagent_id="s", parent_run_id="p", task_prompt="t"),
    "protocore.contracts.llm.LLMObservabilityContext": lambda: {},
    "protocore.contracts.llm.LLMRequest": lambda: dict(model="m", messages=[]),
    "protocore.contracts.llm.LLMResponse": lambda: dict(message=dict(role="assistant"), stop_reason="end_turn"),
    "protocore.contracts.llm.VisionSupport": lambda: {},
    "protocore.contracts.llm.LLMResponseUsage": lambda: {},
    "protocore.contracts.llm.LLMStreamEvent": lambda: dict(name="message_stop"),
    "protocore.contracts.llm.ProviderDelta": lambda: dict(kind="text"),
    "protocore.contracts.llm.ProviderFailure": lambda: dict(reason="timeout", retryable=True),
    "protocore.contracts.outcome.RunCause": lambda: dict(kind="k"),
    "protocore.contracts.tool_registry.ToolGroup": lambda: dict(name="n"),
    "protocore.contracts.tool_registry.ToolVisibilityPolicy": lambda: {},
    "protocore.contracts.attempt_ledger.DeliverableDeclaration": lambda: {'path': 'a.txt'},
    "protocore.contracts.attempt_ledger.VerificationRecord": lambda: {'deliverable_path': 'a', 'exists': True},
    "protocore.contracts.attempt_ledger.AttemptRecord": lambda: {'agent_id': 'a'},
    "protocore.contracts.evidence.RequirementsManifest": lambda: {'revision': '1'},
    "protocore.contracts.evidence.ArtifactDeclaration": lambda: {'artifact_id': 'a', 'reference': 'r', 'media_type': 'text/plain', 'size_bytes': 3, 'digest': 'd'},
    "protocore.contracts.evidence.CitationSpan": lambda: {'claim_id': 'c', 'evidence_record_id': 'e1', 'start_offset': 1, 'end_offset': 4},
    "protocore.contracts.evidence.RunTreeOrigin": lambda: {'run_id': 'r0', 'root_run_id': 'r0', 'depth': 0},
    "protocore.contracts.evidence.EvidenceRecord": lambda: {'record_id': 'e1', 'origin': {'run_id': 'r1', 'root_run_id': 'r0', 'depth': 1, 'parent_run_id': 'r0', 'subagent_id': 's'}, 'producer_id': 'p', 'producer_revision': '1', 'subject_id': 's', 'subject_reference': 'ref', 'digest': 'd', 'observed_at': '2026-01-02T03:04:05Z', 'metadata': {'a': [1, {'b': 2}]}},
    "protocore.contracts.evidence.EvidenceProducerBinding": lambda: {'producer_id': 'p', 'producer_revision': '1'},
    "protocore.contracts.evidence.ToolEvidenceContext": lambda: {},
    "protocore.contracts.evidence.InheritedEvidencePrefix": lambda: {'source_id': 's', 'record_ids': ['a', 'b'], 'digest': 'd'},
    "protocore.contracts.evidence.EvidenceLedger": lambda: {'ledger_id': 'l', 'attempt_owner': {'run_id': 'r0', 'root_run_id': 'r0', 'depth': 0}, 'records': [{'record_id': 'e1', 'origin': {'run_id': 'r1', 'root_run_id': 'r0', 'depth': 1, 'parent_run_id': 'r0', 'subagent_id': 's'}, 'producer_id': 'p', 'producer_revision': '1', 'subject_id': 's', 'subject_reference': 'ref', 'digest': 'd', 'observed_at': '2026-01-02T03:04:05Z', 'metadata': {'a': [1, {'b': 2}]}}], 'inherited': {'source_id': 'src', 'record_ids': ['i1', 'i2'], 'digest': 'd'}},
    "protocore.contracts.evidence.EvidenceLedgerReference": lambda: {'ledger_id': 'l', 'digest': 'd'},
    "protocore.contracts.evidence.CandidateBundle": lambda: {'candidate_id': 'c1', 'run_id': 'r0', 'generation_attempt': 1, 'content_reference': 'ref', 'content_blocks': [{'kind': 'text', 'text': 'hi'}], 'artifacts': [{'artifact_id': 'a', 'reference': 'r', 'media_type': 'text/plain', 'size_bytes': 3, 'digest': 'd'}], 'requirements': {'revision': '1', 'requirements': {'k': ['v', {'n': 1}]}}, 'evidence_ledger': {'ledger_id': 'l', 'digest': 'd'}, 'citations': [{'claim_id': 'c', 'evidence_record_id': 'e1', 'start_offset': 1, 'end_offset': 4}], 'delivery_mode': 'inline', 'reader_capabilities': ['a', 'b']},
    "protocore.contracts.evidence.VerificationFinding": lambda: {'code': 'x', 'severity': 'high', 'evidence_record_ids': ['e1'], 'citation_spans': [{'claim_id': 'c', 'evidence_record_id': 'e1', 'start_offset': 1, 'end_offset': 4}], 'repair_hint': 'h'},
    "protocore.contracts.evidence.VerificationResourceUse": lambda: {'tokens': 1, 'duration_ms': 2, 'cost_microunits': 3},
    "protocore.contracts.evidence.VerificationCheckResult": lambda: {'check_id': 'k', 'revision': '1', 'status': 'pass', 'severity': 'info', 'findings': [{'code': 'x', 'severity': 'high', 'evidence_record_ids': ['e1'], 'citation_spans': [{'claim_id': 'c', 'evidence_record_id': 'e1', 'start_offset': 1, 'end_offset': 4}], 'repair_hint': 'h'}], 'deterministic': True, 'idempotent': False, 'resource_use': {'tokens': 1, 'duration_ms': 2, 'cost_microunits': 3}},
    "protocore.contracts.evidence.VerificationReport": lambda: {'report_id': 'rp', 'candidate_id': 'c1', 'profile_id': 'pf', 'profile_revision': '1', 'results': [{'check_id': 'k', 'revision': '1', 'status': 'pass', 'severity': 'info', 'findings': [{'code': 'x', 'severity': 'high', 'evidence_record_ids': ['e1'], 'citation_spans': [{'claim_id': 'c', 'evidence_record_id': 'e1', 'start_offset': 1, 'end_offset': 4}], 'repair_hint': 'h'}], 'deterministic': True, 'idempotent': False, 'resource_use': {'tokens': 1, 'duration_ms': 2, 'cost_microunits': 3}}], 'decision': 'release'},
    "protocore.contracts.evidence.CandidateReleasedProjection": lambda: {'candidate_id': 'c', 'report_id': 'r', 'decision': 'release', 'content_reference': 'x', 'evidence_ledger': {'ledger_id': 'l', 'digest': 'd'}, 'delivery_mode': 'inline'},
    "protocore.contracts.evidence.VerificationLifecycle": lambda: {},
    "protocore.contracts.hooks.HookResult": lambda: {},
    "protocore.contracts.hooks.HookSpec": lambda: {'id': 'i', 'tenant_id': 't', 'event': 'pre_tool_use', 'executor': 'http'},
    "protocore.contracts.hooks.HookInvocation": lambda: {'hook_id': 'h', 'hook_event': 'pre_tool_use', 'outcome': 'success', 'duration_ms': 3},
    "protocore.contracts.step_settings.StepSettings": lambda: {'turn_id': 't', 'model': 'm'},
    "protocore.contracts.tool_outcome.ToolInvocationRecord": lambda: {'invocation_id': 'i', 'tenant_id': 't', 'run_id': 'r', 'tool_call_id': 'c', 'tool_name': 'n', 'arguments_digest': 'd'},
    "protocore.contracts.resilience.ResilienceDecision": lambda: {'error_class': 'transient_retryable', 'action': 'retry'},
    "protocore.contracts.resilience.RetryBudgetState": lambda: {'tokens': 5.0, 'max_tokens': 10.0, 'token_ratio': 0.1, 'suppress_below_ratio': 0.5},
    "protocore.contracts.resilience.TransportCallSpec": lambda: {},
    "protocore.contracts.middleware.LifecycleScope": lambda: {},
    "protocore.contracts.middleware.LifecycleContext": lambda: {'point': 'pre_tool_use'},
    "protocore.contracts.middleware.LifecycleDecision": lambda: {},
    "protocore.contracts.middleware.LifecycleFailure": lambda: {'owner': 'o', 'point': 'pre_tool_use', 'kind': 'decide', 'error': 'e', 'isolated': True},
    "protocore.contracts.middleware.LifecycleOutcome": lambda: {},
    "protocore.contracts.observability.ManifestValue": lambda: {'sha256': 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'byte_length': 3, 'inline': '[1]'},
    "protocore.contracts.observability.RequestManifest": lambda: {'attempt_id': 'r/abc', 'model': 'm', 'system_prompt': {'sha256': 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'byte_length': 3, 'inline': '[1]'}, 'messages': {'sha256': 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'byte_length': 3, 'inline': None, 'blob_ref': 'b1'}, 'tools': {'sha256': 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'byte_length': 3, 'inline': '[1]'}, 'extra': {'sha256': 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'byte_length': 3, 'inline': '[1]'}, 'max_tokens': 10, 'temperature': None, 'tool_count': 0, 'message_count': 1, 'constants_sha256': 'c', 'request_sha256': 'q', 'identity': {'run_id': 'r', 'tenant_id': None}},

    "protocore.contracts.tools.ToolContext": lambda: dict(tenant_id="t", run_id="r", session_id="s"),
    "protocore.contracts.attempt_ledger.AttemptLedger": lambda: dict(run_id="r"),
    "protocore.tools.ask_user.AskUserOption": lambda: dict(label="L"),
    "protocore.tools.ask_user.AskUserQuestion": lambda: dict(question="Q", allow_custom=True),
    "protocore.tools.ask_user.AskUserInput": lambda: dict(questions=[dict(question="Q", allow_custom=True)]),
    "protocore.tools.ask_user.AskUserAnswer": lambda: dict(question="Q"),
    "protocore.tools.ask_user.AskUserOutput": lambda: dict(answers=[dict(question="Q")]),
    "protocore.tools.memory.RememberInput": lambda: dict(text="t"),
    "protocore.tools.memory.RecallInput": lambda: {},
    "protocore.tools.memory.ForgetInput": lambda: dict(memory_id="m"),
    "protocore.tools.tool_search.ToolSearchInput": lambda: dict(query="q"),
}


def name_of(value):
    kind = type(value)
    return f"{kind.__module__}.{kind.__qualname__}"


def stable(make):
    """What two calls of ``make`` give: the repr when they agree, the type when not."""
    try:
        first = make()
        time.sleep(0.002)  # a millisecond clock moves on between the two
        second = make()
    except Exception as exc:
        return ["raises", type(exc).__name__]
    try:
        same = first == second
    except Exception:
        same = False
    return [name_of(first), repr(first) if same is True else None]


modules = []
for path in sorted((pin / "protocore").rglob("*.py")):
    parts = list(path.relative_to(pin).with_suffix("").parts)
    if parts[-1] == "__init__":
        parts = parts[:-1]
    modules.append(".".join(parts))

declared, instances, native, skipped, unbuilt = {}, {}, [], [], []
for modname in modules:
    try:
        module = importlib.import_module(modname)
    except Exception as exc:
        skipped.append([modname, type(exc).__name__])
        continue
    for attr, cls in sorted(vars(module).items()):
        if type(cls).__name__ == "_Unbuilt" and str(cls) == f"<unbuilt {modname}.{attr}>":
            unbuilt.append(f"{modname}.{attr}")
            continue
        if not isinstance(cls, type) or cls.__qualname__ != attr or not hasattr(cls, "model_fields"):
            continue
        if cls.__module__ not in (modname, "protocore._rs." + modname) and not cls.__module__.startswith(
                "protocore._rs"):
            continue
        qual = f"{modname}.{attr}"
        if qual in declared:
            continue
        fields = {}
        for fname, info in dict(cls.model_fields).items():
            entry = {"required": info.is_required()}
            entry["default"] = stable(lambda: info.get_default())
            factory = getattr(info, "default_factory", "<missing>")
            entry["factory"] = "<missing>" if isinstance(factory, str) else factory is not None
            if factory is not None and not isinstance(factory, str):
                entry["takes_data"] = getattr(info, "default_factory_takes_data", "<missing>")
                entry["built"] = stable(lambda: info.get_default(call_default_factory=True, validated_data={}))
            fields[fname] = entry
        declared[qual] = fields
        if type(cls).__module__.startswith("pydantic"):
            continue
        native.append(qual)
        sample = SAMPLES.get(qual)
        if sample is None:
            instances[qual] = "no sample input"
            continue
        out = {}
        for fname, info in dict(cls.model_fields).items():
            if fname in sample() or info.is_required():
                continue

            def read(fname=fname):
                return getattr(cls(**sample()), fname)

            def truth(fname=fname):
                return bool(getattr(cls(**sample()), fname))

            out[fname] = {"value": stable(read), "bool": stable(truth)}

        def dumped(mode):
            def go():
                return sorted((k, name_of(v)) for k, v in cls(**sample()).model_dump(mode=mode).items())
            return go

        out["<model_dump>"] = stable(dumped("python"))
        out["<model_dump json>"] = stable(dumped("json"))
        instances[qual] = out

print(json.dumps({"declared": declared, "instances": instances, "native": native, "skipped": skipped,
                  "unbuilt": unbuilt}))
'''


@pytest.fixture(scope="module")
def scans() -> dict[str, dict]:
    pin = _pinned_tree()
    out = {}
    for side in ("pin", "wheel"):
        env = {k: v for k, v in os.environ.items() if k != "PYTHONPATH"}
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        done = subprocess.run([sys.executable, "-P", "-c", SCAN, str(pin), side], capture_output=True, text=True,
                              env=env)
        assert done.returncode == 0, done.stderr[-4000:]
        out[side] = json.loads(done.stdout)
    return out


def test_the_scan_reaches_every_model(scans: dict[str, dict]) -> None:
    pin, wheel = scans["pin"], scans["wheel"]
    assert not pin["skipped"] and not wheel["skipped"], (pin["skipped"], wheel["skipped"])
    # A model the wheel does not build yet is a stand-in the gate counts
    # elsewhere; every other model of the pin is scanned on both sides.
    assert not pin["unbuilt"]
    stand_ins = set(wheel["unbuilt"]) & set(pin["declared"])
    assert sorted(set(wheel["declared"]) | stand_ins) == sorted(pin["declared"])
    # The extension builds models of its own; the scan must find them.
    assert "protocore.runtime.events.envelope.TurnEvent" in wheel["native"]
    assert not pin["native"]


def test_every_field_declares_the_pins_default(scans: dict[str, dict]) -> None:
    pin, wheel = scans["pin"]["declared"], scans["wheel"]["declared"]
    differ = [
        f"{model}.{field}: pin {pin[model][field]} wheel {wheel[model].get(field)}"
        for model in pin
        for field in pin[model]
        if model in wheel and wheel[model].get(field) != pin[model][field]
    ]
    assert not differ, "\n".join(differ)


# Fields the pin freezes into a ``MappingProxyType``; the model base builds that read with ``frozen_json``
# (until it lands the native field holds a ``dict``; listed in ``test_contracts_core_parity.py``).
FROZEN_JSON_PENDING = {"protocore.contracts.evidence.RequirementsManifest.requirements",
                       "protocore.contracts.evidence.EvidenceRecord.metadata"}


def test_every_native_model_fills_a_left_out_field_as_the_pin(scans: dict[str, dict]) -> None:
    wheel = scans["wheel"]["instances"]
    assert wheel, "no natively built model found"
    pin_side = subprocess.run(
        [sys.executable, "-P", "-c", SCAN.replace('if type(cls).__module__.startswith("pydantic"):\n            continue',
                                                  "if qual not in NATIVE:\n            continue")
         .replace("declared, instances", f"NATIVE = {sorted(wheel)!r}\ndeclared, instances"),
         str(_pinned_tree()), "pin"],
        capture_output=True, text=True, env={**{k: v for k, v in os.environ.items() if k != "PYTHONPATH"},
                                              "PYTHONDONTWRITEBYTECODE": "1"},
    )
    assert pin_side.returncode == 0, pin_side.stderr[-4000:]
    pin = json.loads(pin_side.stdout)["instances"]
    missing = [model for model, got in wheel.items() if got == "no sample input"]
    assert not missing, f"native models without a sample input in the scan: {missing}"
    differ = [
        f"{model}.{field}: pin {pin[model].get(field)} wheel {got}"
        for model in wheel
        for field, got in wheel[model].items()
        if pin[model].get(field) != got and f"{model}.{field}" not in FROZEN_JSON_PENDING
    ]
    differ += [f"{model}.{field}: only the pin fills it" for model in pin for field in pin[model]
               if field not in wheel[model]]
    assert not differ, "\n".join(differ)
