# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The parity matrix of the contracts-core area: the questions asked of the pin and the wheel.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_contracts_core_parity.py`` runs it twice and compares.

To add a model: one entry in ``MODELS`` (module, class, valid inputs, inputs
that must be refused) and, if it has methods, a function in ``CALLS``. Each
valid input is asked: construction, ``model_validate`` and
``model_validate_json`` (both from the dump), every dump keyword,
``model_copy`` (shallow, deep, update), ``==``, ``hash``, ``pickle`` on every
protocol, ``copy``/``deepcopy``, ``repr``, ``fields_set``, assignment, the
JSON schema's property names. Each refused input is asked for the error type
and the whole ``errors()`` list.
"""
from __future__ import annotations

import copy
import importlib
import json
import pickle
import sys
import re
import warnings
from pathlib import Path
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

import pydantic  # noqa: E402


SET_KEYS: set[str] = set()


def note_set_fields(cls) -> None:
    """Names of fields typed as a set: Pydantic dumps one in hash order (a
    list in JSON mode, different from process to process); the wheel dumps it
    sorted. Both are compared as sets."""
    import typing

    for name, info in cls.model_fields.items():
        ann = info.annotation
        parts = [ann, *typing.get_args(ann)]
        if any(typing.get_origin(a) in (set, frozenset) or a in (set, frozenset) for a in parts):
            SET_KEYS.add(name)


def settled(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: (sorted((settled(v) for v in vals), key=repr) if k in SET_KEYS and isinstance(vals, list) else settled(vals))
                for k, vals in value.items()}
    if isinstance(value, list):
        return [settled(v) for v in value]
    return value


def plain(value: Any) -> Any:
    """Reduce an answer to data both sides compare as data."""
    import datetime

    if isinstance(value, datetime.datetime):
        # The instant, not the class of its zone (Pydantic's ``TzInfo(0)`` and ``timezone.utc`` are one zone).
        return ["datetime", value.isoformat(), None if value.tzinfo is None else value.utcoffset().total_seconds()]
    if isinstance(value, BaseException):
        return ["exc", type(value).__name__, str(value)]
    if isinstance(value, (set, frozenset)):
        return [type(value).__name__, sorted((plain(v) for v in value), key=repr)]
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    if isinstance(value, (str, int, float, bool)) or value is None:
        return value
    if isinstance(value, BaseException):
        return ["exc", type(value).__name__, str(value)]
    return ["repr", repr(value)]


def unqualified(text: str) -> str:
    """A native class names itself ``module.Class`` where a Python class says ``Class`` in an
    ``AttributeError`` / ``TypeError`` of the interpreter's own; both are compared by the short name."""
    text = re.sub(r"'protocore(?:\.\w+)+\.(\w+)'", r"'\1'", text)
    # PyO3 words an argument error of a function a little differently from CPython: it does not say
    # "keyword-only" and pluralises "1 positional arguments". The count, names and class are compared.
    text = text.replace("required keyword-only argument", "required keyword argument")
    return re.sub(r"takes (\d+) positional arguments? but", r"takes \1 positional argument(s) but", text)


def refusal(fn) -> Any:
    """What a refused input answers: the exception class, and for a Pydantic
    ``ValidationError`` how many errors. The wheel's ``errors()`` list is one
    ``value_error`` with serde's message, not Pydantic's typed list (a known
    limit of the model base, ``docs/native/types.md``); a refusal that is not
    a ``ValidationError`` (a validator's own ``ValueError``) is compared whole."""
    try:
        return ["accepted", plain(fn())]
    except pydantic.ValidationError:
        return ["raised", "ValidationError"]
    except BaseException as error:  # noqa: BLE001
        return ["raised", type(error).__name__, unqualified(str(error))]


def call(fn) -> Any:
    try:
        return settled(plain(fn()))
    except pydantic.ValidationError as error:
        return ["raised", "ValidationError", error.error_count(), plain(error.errors(include_url=False, include_context=False))]
    except BaseException as error:  # noqa: BLE001 - the matrix records every refusal
        return ["raised", type(error).__name__, unqualified(str(error))]


DUMP_KEYWORDS: list[dict[str, Any]] = [
    {}, {"mode": "json"}, {"exclude_unset": True}, {"exclude_defaults": True}, {"exclude_none": True},
    {"exclude_unset": True, "mode": "json"}, {"exclude_defaults": True, "mode": "json"},
    {"by_alias": True}, {"round_trip": True}, {"warnings": False},
]


def model_class(module: str, name: str):
    return getattr(importlib.import_module(module), name)


def ask_model(out: dict[str, Any], key: str, cls, valid: list[dict[str, Any]], refused: list[Any]) -> None:
    note_set_fields(cls)
    out[f"{key}.is_pydantic_like"] = call(lambda: (hasattr(cls, "model_fields"), sorted(cls.model_fields),
                                                    hasattr(cls, "model_validate_json")))
    out[f"{key}.fields.required"] = call(lambda: {n: f.is_required() for n, f in cls.model_fields.items()})
    out[f"{key}.fields.defaults"] = call(lambda: {n: (None if f.is_required() else _default_of(f))
                                                  for n, f in cls.model_fields.items()})
    out[f"{key}.schema.props"] = call(lambda: sorted(cls.model_json_schema()["properties"]))
    out[f"{key}.schema.required"] = call(lambda: sorted(cls.model_json_schema().get("required", [])))
    for i, data in enumerate(valid):
        k = f"{key}.v{i}"
        made = call(lambda: cls(**data))
        if isinstance(made, list) and made[:1] == ["raised"]:
            out[f"{k}.construct"] = made
            continue
        model = cls(**data)
        stamp = {n for n, f in cls.model_fields.items() if f.default_factory is not None
                 and n in ("declared_at", "when", "created_at", "at", "started_at", "ts")}
        volatile = tuple(sorted(stamp))

        def dumped(**kw):
            d = model.model_dump(**kw)
            for n in volatile:
                d.pop(n, None)
            return d

        out[f"{k}.construct.type"] = type(model).__name__
        for n, kw in enumerate(DUMP_KEYWORDS):
            out[f"{k}.dump.{n}"] = call(lambda kw=kw: dumped(**kw))
        out[f"{k}.dump.include"] = call(lambda: dumped(include=set(list(cls.model_fields)[:2])))
        out[f"{k}.dump.exclude"] = call(lambda: dumped(exclude=set(list(cls.model_fields)[:1])))
        out[f"{k}.json"] = call(lambda: (lambda d: {a: b for a, b in d.items() if a not in volatile})(
            json.loads(model.model_dump_json())))
        out[f"{k}.json.exclude_none"] = call(lambda: (lambda d: {a: b for a, b in d.items() if a not in volatile})(
            json.loads(model.model_dump_json(exclude_none=True))))
        out[f"{k}.json.indent"] = call(lambda: len(model.model_dump_json(indent=2)) > 0)
        out[f"{k}.fields_set"] = call(lambda: sorted(model.model_fields_set))
        for field in cls.model_fields:
            if field not in volatile:
                out[f"{k}.get.{field}"] = call(lambda f=field: getattr(model, f))
                out[f"{k}.get.{field}.type"] = call(lambda f=field: type(getattr(model, f)).__name__)
        redump = json.loads(model.model_dump_json())
        out[f"{k}.validate.dict"] = call(lambda: dumped_of(cls.model_validate(model.model_dump(mode="json")), volatile))
        out[f"{k}.validate.json"] = call(lambda: dumped_of(cls.model_validate_json(json.dumps(redump)), volatile))
        out[f"{k}.validate.self"] = call(lambda: cls.model_validate(model) is model)
        out[f"{k}.validate.fields_set"] = call(lambda: sorted(cls.model_validate(redump).model_fields_set))
        out[f"{k}.validate.strict_off_extra"] = refusal(lambda: cls.model_validate({**redump, "zz_extra": 1}).model_dump().keys().__len__())
        shallow = model.model_copy()
        deep_made = call(lambda: model.model_copy(deep=True))
        out[f"{k}.copy.deep"] = deep_made if isinstance(deep_made, list) and deep_made[:1] == ["raised"] else "made"
        deep = shallow if out[f"{k}.copy.deep"] != "made" else model.model_copy(deep=True)
        out[f"{k}.copy.eq"] = call(lambda: (shallow == model, deep == model, type(shallow).__name__))
        out[f"{k}.copy.fields_set"] = call(lambda: (sorted(shallow.model_fields_set), sorted(deep.model_fields_set)))
        for field in cls.model_fields:
            v = getattr(model, field)
            if isinstance(v, (list, dict, set)):
                out[f"{k}.copy.{field}.shared"] = call(lambda f=field: (getattr(shallow, f) is getattr(model, f),
                                                                        getattr(deep, f) is getattr(model, f)))
        out[f"{k}.copy.update"] = call(lambda: dumped_of(model.model_copy(update={list(cls.model_fields)[0]: getattr(
            model, list(cls.model_fields)[0])}), volatile))
        out[f"{k}.copy.copy"] = call(lambda: (copy.copy(model) == model, copy.deepcopy(model) == model))
        out[f"{k}.eq.self"] = call(lambda: model == cls(**data) if not volatile else True)
        out[f"{k}.eq.other_type"] = call(lambda: model == object())
        out[f"{k}.ne"] = call(lambda: model != model.model_copy())
        out[f"{k}.hash"] = call(lambda: hash(model) == hash(model.model_copy()))
        out[f"{k}.repr.head"] = call(lambda: repr(model).split("(")[0])
        out[f"{k}.repr.stable"] = call(lambda: repr(model) == repr(model.model_copy()))
        out[f"{k}.iter"] = call(lambda: sorted(k2 for k2, _ in model))
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            back = call(lambda p=protocol: pickle.loads(pickle.dumps(model, protocol=p)))
            if isinstance(back, list) and back[:1] == ["raised"]:
                out[f"{k}.pickle.{protocol}"] = back
                continue
            restored = pickle.loads(pickle.dumps(model, protocol=protocol))
            out[f"{k}.pickle.{protocol}.eq"] = call(lambda: restored == model)
            out[f"{k}.pickle.{protocol}.type"] = type(restored).__name__
            out[f"{k}.pickle.{protocol}.fields_set"] = call(lambda: sorted(restored.model_fields_set))
            out[f"{k}.pickle.{protocol}.dump"] = call(lambda: dumped_of(restored, volatile))
        first = list(cls.model_fields)[0]
        out[f"{k}.setattr"] = call(lambda: setattr(model, first, getattr(model, first)))
        out[f"{k}.setattr.unknown"] = call(lambda: setattr(model, "zz_unknown", 1))
        out[f"{k}.delattr"] = call(lambda: delattr(model, first))
        out[f"{k}.construct_unvalidated"] = call(lambda: dumped_of(cls.model_construct(**data), volatile))
    for i, bad in enumerate(refused):
        k = f"{key}.bad{i}"
        out[f"{k}.construct"] = refusal(lambda: dumped_of(cls(**bad) if isinstance(bad, dict) else cls(bad)))
        out[f"{k}.validate"] = refusal(lambda: dumped_of(cls.model_validate(bad)))
        out[f"{k}.validate_json"] = refusal(lambda: dumped_of(cls.model_validate_json(json.dumps(bad, default=repr))))


def sequence_inputs(out: dict[str, Any], key: str, cls) -> None:
    """A sequence is not a mapping: the pin refuses it (``model_type``)."""
    for name, value in (("empty_list", []), ("empty_tuple", ()), ("one", ["a"])):
        out[f"seq.{key}.{name}"] = refusal(lambda v=value: dumped_of(cls.model_validate(v)))


def _default_of(field) -> Any:
    import datetime

    value = field.get_default(call_default_factory=True)
    # A clock default is compared by its kind: it is the time of the call.
    return ["now", type(value).__name__] if isinstance(value, datetime.datetime) else plain(value)


def dumped_of(model, volatile=()) -> Any:
    d = model.model_dump()
    for n in volatile:
        d.pop(n, None)
    return d


# --------------------------------------------------------------- the models
# (module, class, valid inputs, refused inputs)
MODELS: dict[str, tuple[str, str, list[dict[str, Any]], list[Any]]] = {
    "tool_visibility_policy": ("protocore.contracts.tool_registry", "ToolVisibilityPolicy", [
        {}, {"visible": {"a", "b"}}, {"visible": ["a"], "blocked": ["x"], "pinned": {"p"}, "forced_pinned": ["f", "g"]},
        {"forced_pinned": frozenset({"Read"})},
    ], [
        {"visible": "abc"}, {"visible": [1]}, {"blocked": 3}, {"forced_pinned": None}, {"extra": 1}, 5, None,
        {"visible": {"a": 1}},
    ]),
    "run_cause": ("protocore.contracts.outcome", "RunCause", [
        {"kind": "k"}, {"kind": "llm_rate_limit", "detail": "slow"},
        {"kind": "k", "failure": {"reason": "timeout", "retryable": True, "retry_after_seconds": 2.5}},
        {"kind": "k", "failure": None},
    ], [
        {}, {"kind": 1}, {"kind": "k", "extra": 1}, {"kind": "k", "failure": {"reason": "nonsense", "retryable": True}},
        {"kind": "k", "failure": {"reason": "timeout"}}, {"kind": "k", "detail": None}, 5, None,
    ]),
    "tool_group": ("protocore.contracts.tool_registry", "ToolGroup", [
        {"name": "n"}, {"name": "n", "description": "d", "dynamic": True, "prefix": "Mcp_", "load": "lazy",
                        "instructions": "rules"},
        {"name": "x", "load": "eager"},
    ], [
        {}, {"name": 1}, {"name": "n", "load": "bad"}, {"name": "n", "dynamic": "maybe"}, {"name": "n", "extra": 1},
        {"name": None}, {"name": "n", "prefix": 3}, 5,
    ]),
}


ORIGIN = {"run_id": "r1", "root_run_id": "r0", "depth": 1, "parent_run_id": "r0", "subagent_id": "s"}
ROOT_ORIGIN = {"run_id": "r0", "root_run_id": "r0", "depth": 0}
RECORD = {"record_id": "e1", "origin": ORIGIN, "producer_id": "p", "producer_revision": "1", "subject_id": "s",
          "subject_reference": "ref", "digest": "d", "observed_at": "2026-01-02T03:04:05Z", "metadata": {"a": [1, {"b": 2}]}}
ARTIFACT = {"artifact_id": "a", "reference": "r", "media_type": "text/plain", "size_bytes": 3, "digest": "d"}
CITATION = {"claim_id": "c", "evidence_record_id": "e1", "start_offset": 1, "end_offset": 4}
LEDGER_REF = {"ledger_id": "l", "digest": "d"}
REQUIREMENTS = {"revision": "1", "requirements": {"k": ["v", {"n": 1}]}}
FINDING = {"code": "x", "severity": "high", "evidence_record_ids": ["e1"], "citation_spans": [CITATION], "repair_hint": "h"}
USE = {"tokens": 1, "duration_ms": 2, "cost_microunits": 3}
CHECK = {"check_id": "k", "revision": "1", "status": "pass", "severity": "info", "findings": [FINDING],
         "deterministic": True, "idempotent": False, "resource_use": USE}
CANDIDATE = {"candidate_id": "c1", "run_id": "r0", "generation_attempt": 1, "content_reference": "ref",
             "content_blocks": [{"kind": "text", "text": "hi"}], "artifacts": [ARTIFACT], "requirements": REQUIREMENTS,
             "evidence_ledger": LEDGER_REF, "citations": [CITATION], "delivery_mode": "inline",
             "reader_capabilities": ["a", "b"]}
REPORT = {"report_id": "rp", "candidate_id": "c1", "profile_id": "pf", "profile_revision": "1", "results": [CHECK],
          "decision": "release"}
LEDGER = {"ledger_id": "l", "attempt_owner": ROOT_ORIGIN, "records": [RECORD],
          "inherited": {"source_id": "src", "record_ids": ["i1", "i2"], "digest": "d"}}

MODELS.update({
    "deliverable_declaration": ("protocore.contracts.attempt_ledger", "DeliverableDeclaration", [
        {"path": "a.txt"}, {"path": "d", "kind": "directory", "required": False, "min_size_bytes": 0, "sha256_expected": "a" * 64,
                            "declared_by_agent": "ag", "declared_at": "2026-01-02T03:04:05Z", "summary": "s" * 400},
        {"path": "x", "kind": "artifact_id", "required": "true"},
    ], [
        {}, {"path": ""}, {"path": "a", "kind": "bad"}, {"path": "a", "min_size_bytes": -1}, {"path": "a", "sha256_expected": "ABC"},
        {"path": "a", "summary": "s" * 401}, {"path": "a", "extra": 1}, {"path": 1}, {"path": "a", "required": "maybe"},
        {"path": "a", "declared_at": "not a date"}, 5, None,
    ]),
    "verification_record": ("protocore.contracts.attempt_ledger", "VerificationRecord", [
        {"deliverable_path": "a", "exists": True},
        {"deliverable_path": "a", "exists": False, "when": "2026-01-02T03:04:05Z", "size_bytes": 0, "content_hash": "f" * 64,
         "valid_by_schema": False, "schema_kind": "json", "verifier_id": "v", "error": "e" * 500},
        {"deliverable_path": "a", "exists": 1, "valid_by_schema": "false"},
    ], [
        {}, {"deliverable_path": "a"}, {"deliverable_path": "", "exists": True}, {"deliverable_path": "a", "exists": True, "size_bytes": -1},
        {"deliverable_path": "a", "exists": True, "content_hash": "xyz"}, {"deliverable_path": "a", "exists": True, "error": "e" * 501},
        {"deliverable_path": "a", "exists": "perhaps"}, {"deliverable_path": "a", "exists": True, "zz": 1}, 5,
    ]),
    "attempt_record": ("protocore.contracts.attempt_ledger", "AttemptRecord", [
        {"agent_id": "a"}, {"agent_id": "a", "parent_call_id": "p", "started_at": "2026-01-02T03:04:05Z", "ended_at": "2026-01-02T03:04:06Z",
                            "iteration_count": 3, "self_reported_status": "success", "runtime_status": "failed_max_iter",
                            "deliverables_touched": ["x", "y"], "failure_class": "f"},
        {"agent_id": "a", "iteration_count": "4", "runtime_status": None},
    ], [
        {}, {"agent_id": ""}, {"agent_id": "a", "iteration_count": -1}, {"agent_id": "a", "self_reported_status": "bad"},
        {"agent_id": "a", "runtime_status": "bad"}, {"agent_id": "a", "deliverables_touched": "x"}, {"agent_id": "a", "zz": 1}, 5,
    ]),
    "requirements_manifest": ("protocore.contracts.evidence", "RequirementsManifest", [
        {"revision": "1"}, REQUIREMENTS, {"revision": "r", "requirements": {"b": 1, "a": {"z": [1, 2], "y": None}}},
    ], [{}, {"revision": 1}, {"revision": "1", "requirements": []}, {"revision": "1", "requirements": {"a": float("nan")}},
        {"revision": "1", "requirements": {1: 2}}, {"revision": "1", "zz": 1}, 5]),
    "artifact_declaration": ("protocore.contracts.evidence", "ArtifactDeclaration", [ARTIFACT, {**ARTIFACT, "size_bytes": 0}],
        [{}, {**ARTIFACT, "size_bytes": -1}, {**ARTIFACT, "size_bytes": "x"}, {**ARTIFACT, "zz": 1}, 5]),
    "citation_span": ("protocore.contracts.evidence", "CitationSpan", [CITATION, {**CITATION, "start_offset": 0, "end_offset": 0}],
        [{}, {**CITATION, "end_offset": 0}, {**CITATION, "start_offset": -1}, {**CITATION, "zz": 1}, 5]),
    "run_tree_origin": ("protocore.contracts.evidence", "RunTreeOrigin", [
        ROOT_ORIGIN, ORIGIN, {"run_id": "a", "root_run_id": "r", "depth": 2, "parent_run_id": "p", "subagent_id": "s"},
    ], [
        {}, {**ROOT_ORIGIN, "depth": -1}, {**ROOT_ORIGIN, "depth": 1}, {**ORIGIN, "parent_run_id": None},
        {"run_id": "a", "root_run_id": "b", "depth": 0}, {**ROOT_ORIGIN, "parent_run_id": "x"}, {**ORIGIN, "run_id": ""},
        {**ROOT_ORIGIN, "zz": 1}, 5,
    ]),
    "evidence_record": ("protocore.contracts.evidence", "EvidenceRecord", [RECORD, {**RECORD, "metadata": {}}],
        [{}, {**RECORD, "record_id": ""}, {**RECORD, "origin": {}}, {**RECORD, "metadata": []}, {**RECORD, "observed_at": "bad"},
         {**RECORD, "producer_id": ""}, {**RECORD, "zz": 1}, 5]),
    "evidence_producer_binding": ("protocore.contracts.evidence", "EvidenceProducerBinding", [{"producer_id": "p", "producer_revision": "1"}],
        [{}, {"producer_id": "", "producer_revision": "1"}, {"producer_id": "p", "producer_revision": ""}, {"producer_id": "p"}, 5]),
    "tool_evidence_context": ("protocore.contracts.evidence", "ToolEvidenceContext", [
        {}, {"origin": ORIGIN, "producer_binding": {"producer_id": "p", "producer_revision": "1"}, "admission_deferred": True},
    ], [{"origin": 1}, {"admission_deferred": "x"}, {"zz": 1}, 5]),
    "inherited_evidence_prefix": ("protocore.contracts.evidence", "InheritedEvidencePrefix", [
        {"source_id": "s", "record_ids": ["a", "b"], "digest": "d"},
    ], [{}, {"source_id": "s", "record_ids": [], "digest": "d"}, {"source_id": "", "record_ids": [], "digest": "d"}, {"source_id": "s", "record_ids": ["a", "a"], "digest": "d"},
        {"source_id": "s", "record_ids": ["a", ""], "digest": "d"}, {"source_id": "s", "record_ids": "a", "digest": "d"}, 5]),
    "evidence_ledger": ("protocore.contracts.evidence", "EvidenceLedger", [
        LEDGER, {"ledger_id": "l", "attempt_owner": ROOT_ORIGIN}, {"ledger_id": "l", "attempt_owner": ROOT_ORIGIN, "records": [RECORD, {**RECORD, "record_id": "e2"}]},
    ], [{}, {**LEDGER, "ledger_id": ""}, {**LEDGER, "records": [RECORD, RECORD]}, {"ledger_id": "l"}, {**LEDGER, "zz": 1}, 5]),
    "evidence_ledger_reference": ("protocore.contracts.evidence", "EvidenceLedgerReference", [LEDGER_REF],
        [{}, {"ledger_id": "l"}, {**LEDGER_REF, "zz": 1}, 5]),
    "candidate_bundle": ("protocore.contracts.evidence", "CandidateBundle", [
        CANDIDATE, {**CANDIDATE, "content_reference": None, "reader_capabilities": []},
    ], [{}, {**CANDIDATE, "generation_attempt": -1}, {**CANDIDATE, "delivery_mode": "bad"}, {**CANDIDATE, "content_blocks": [], "content_reference": None, "artifacts": []},
        {**CANDIDATE, "candidate_id": ""}, {**CANDIDATE, "reader_capabilities": "ab"}, {**CANDIDATE, "zz": 1}, 5]),
    "verification_finding": ("protocore.contracts.evidence", "VerificationFinding", [FINDING, {"code": "c", "severity": "low"}],
        [{}, {"code": "c", "severity": "bad"}, {**FINDING, "citation_spans": [{}]}, {"code": 1, "severity": "error"}, 5]),
    "verification_resource_use": ("protocore.contracts.evidence", "VerificationResourceUse", [USE, {"tokens": 0, "duration_ms": 0, "cost_microunits": 0}],
        [{}, {**USE, "tokens": -1}, {**USE, "duration_ms": -1}, {**USE, "cost_microunits": -1}, {**USE, "tokens": "x"}, 5]),
    "verification_check_result": ("protocore.contracts.evidence", "VerificationCheckResult", [CHECK, {**CHECK, "findings": []}],
        [{}, {**CHECK, "deterministic": 1}, {**CHECK, "idempotent": "true"}, {**CHECK, "status": "bad"}, {**CHECK, "resource_use": {}}, 5]),
    "verification_report": ("protocore.contracts.evidence", "VerificationReport", [REPORT, {**REPORT, "results": []}],
        [{}, {**REPORT, "decision": "bad"}, {**REPORT, "results": [{}]}, {**REPORT, "zz": 1}, 5]),
    "candidate_released_projection": ("protocore.contracts.evidence", "CandidateReleasedProjection", [
        {"candidate_id": "c", "report_id": "r", "decision": "release", "content_reference": "x", "evidence_ledger": LEDGER_REF, "delivery_mode": "inline"},
        {"candidate_id": "c", "report_id": "r", "decision": "release", "content_blocks": [{"kind": "text", "text": "t"}], "artifacts": [ARTIFACT],
         "citations": [CITATION], "evidence_ledger": LEDGER_REF, "delivery_mode": "inline"},
    ], [{}, {"candidate_id": "c", "report_id": "r", "decision": "bad", "evidence_ledger": LEDGER_REF, "delivery_mode": "inline"},
        {"candidate_id": "c", "report_id": "r", "decision": "release", "evidence_ledger": LEDGER_REF, "delivery_mode": "inline"}, 5]),
    "verification_lifecycle": ("protocore.contracts.evidence", "VerificationLifecycle", [
        {}, {"state": "not_requested"}, {"state": "requested", "ledger": LEDGER, "repair_cycles": 2, "restore_error": "e"},
        {"state": "judged", "ledger": LEDGER, "candidate": CANDIDATE, "report": REPORT},
    ], [{"state": "bad"}, {"repair_cycles": -1}, {"zz": 1}, {"state": "judged"}, {"candidate": {}}, 5]),
    "hook_result": ("protocore.contracts.hooks", "HookResult", [
        {}, {"action": "deny", "reason": "r", "modifications": {"a": 1}, "raw_results": [{"x": 1}]}, {"action": "allow"},
    ], [{"action": "bad"}, {"modifications": []}, {"raw_results": [1]}, {"reason": 1}, {"zz": 1}, 5]),
    "hook_spec": ("protocore.contracts.hooks", "HookSpec", [
        {"id": "i", "tenant_id": "t", "event": "pre_tool_use", "executor": "http"},
        {"id": "i", "tenant_id": "t", "event": "pre_tool_use", "executor": "http", "config": {"a": 1}, "matchers": {"m": 2},
         "priority": 5, "failure_mode": "fail_run", "enabled": False, "bundled": True, "name": "n"},
    ], [{}, {"id": "i", "tenant_id": "t", "event": "bad", "executor": "http"}, {"id": "i", "tenant_id": "t", "event": "pre_tool_use", "executor": "bad"},
        {"id": "i", "tenant_id": "t", "event": "pre_tool_use", "executor": "http", "failure_mode": "bad"}, {"id": 1}, 5]),
    "hook_invocation": ("protocore.contracts.hooks", "HookInvocation", [
        {"hook_id": "h", "hook_event": "pre_tool_use", "outcome": "success", "duration_ms": 3},
        {"hook_id": "h", "hook_event": "pre_tool_use", "outcome": "error", "duration_ms": 0, "error": "e"},
    ], [{}, {"hook_id": "h", "hook_event": "pre_tool_use", "outcome": "bad", "duration_ms": 3}, {"hook_id": "h", "hook_event": "bad", "outcome": "success", "duration_ms": 3},
        {"hook_id": "h", "hook_event": "pre_tool_use", "outcome": "success"}, 5]),
    "step_settings": ("protocore.contracts.step_settings", "StepSettings", [
        {"turn_id": "t", "model": "m"},
        {"turn_id": "t", "attempt": 2, "model": "m", "provider_model": "pm", "provider_rung": 1, "thinking_enabled": True, "reasoning_effort": "high",
         "forced_tool": "T", "tool_surface_digest": "d", "tool_count": 3, "tool_policy_digest": "p", "rules_mark": "r", "execution_profile": "e",
         "run_mode": "m", "max_output_tokens": 10, "context_window": 100, "max_turns_per_run": 5, "tool_timeout_seconds": 1.5,
         "request_manifest_id": "x", "digest": "dd", "changed": ["a", "b"]},
    ], [{}, {"turn_id": "t"}, {"turn_id": "t", "model": "m", "attempt": "x"}, {"turn_id": "t", "model": "m", "changed": "ab"},
        {"turn_id": "t", "model": "m", "zz": 1}, 5]),
    "tool_invocation_record": ("protocore.contracts.tool_outcome", "ToolInvocationRecord", [
        {"invocation_id": "i", "tenant_id": "t", "run_id": "r", "tool_call_id": "c", "tool_name": "n", "arguments_digest": "d"},
        {"invocation_id": "i", "tenant_id": "t", "run_id": "r", "tool_call_id": "c", "tool_name": "n", "arguments_digest": "d", "step": 2,
         "repeat_safe": True, "state": "finished", "outcome": {"ok": True, "n": [1]}},
    ], [{}, {"invocation_id": "i"}, {"invocation_id": "i", "tenant_id": "t", "run_id": "r", "tool_call_id": "c", "tool_name": "n", "arguments_digest": "d", "state": "bad"},
        {"invocation_id": "i", "tenant_id": "t", "run_id": "r", "tool_call_id": "c", "tool_name": "n", "arguments_digest": "d", "outcome": []}, 5]),
    "resilience_decision": ("protocore.contracts.resilience", "ResilienceDecision", [
        {"error_class": "transient_retryable", "action": "retry"}, {"error_class": "transient_retryable", "action": "retry", "retryable": True, "backoff_seconds": 1.5,
                                                          "finalization_recommended": True, "reason_detail": "r"},
    ], [{}, {"error_class": "bad", "action": "retry"}, {"error_class": "transient_retryable", "action": "bad"},
        {"error_class": "transient_retryable", "action": "retry", "backoff_seconds": -1.0}, {"error_class": "transient_retryable", "action": "retry", "zz": 1}, 5]),
    "retry_budget_state": ("protocore.contracts.resilience", "RetryBudgetState", [
        {"tokens": 5.0, "max_tokens": 10.0, "token_ratio": 0.1, "suppress_below_ratio": 0.5},
        {"tokens": 0, "max_tokens": 1, "token_ratio": 0, "suppress_below_ratio": 1},
    ], [{}, {"tokens": 5.0, "max_tokens": 0.0, "token_ratio": 0.1, "suppress_below_ratio": 0.5},
        {"tokens": 5.0, "max_tokens": 10.0, "token_ratio": -0.1, "suppress_below_ratio": 0.5},
        {"tokens": 5.0, "max_tokens": 10.0, "token_ratio": 0.1, "suppress_below_ratio": 1.5}, {"tokens": "x", "max_tokens": 1, "token_ratio": 0, "suppress_below_ratio": 0}, 5]),
    "transport_call_spec": ("protocore.contracts.resilience", "TransportCallSpec", [
        {}, {"host_key": "h", "tool": "t", "method": "m", "method_class": "c", "idempotent": False, "timeout_ms": 5, "extra": {"a": [1, {"b": 2}]}},
    ], [{"timeout_ms": -1}, {"extra": []}, {"host_key": 1}, {"zz": 1}, 5]),
})


FAILURE = {"owner": "o", "point": "pre_tool_use", "kind": "decide", "error": "e", "isolated": True}
MODELS.update({
    "lifecycle_scope": ("protocore.contracts.middleware", "LifecycleScope", [
        {}, {"tenant_id": "t"}, {"tenant_id": "t", "session_id": "s", "run_id": "r"},
    ], [{"tenant_id": 1}, {"run_id": []}, {"zz": 1}, 5]),
    "lifecycle_context": ("protocore.contracts.middleware", "LifecycleContext", [
        {"point": "pre_tool_use"}, {"point": "post_tool_use", "run_id": "r", "session_id": "s", "tenant_id": "t", "payload": {"a": [1, {"b": 2}]}},
    ], [{}, {"point": "bad"}, {"point": "pre_tool_use", "payload": []}, {"point": "pre_tool_use", "run_id": 1}, 5]),
    "lifecycle_decision": ("protocore.contracts.middleware", "LifecycleDecision", [
        {}, {"verdict": "deny", "reason": "r", "approval_token": "t", "replacement": {"a": 1}}, {"verdict": "require_approval"},
    ], [{"verdict": "bad"}, {"replacement": []}, {"reason": 1}, {"zz": 1}, 5]),
    "lifecycle_failure": ("protocore.contracts.middleware", "LifecycleFailure", [FAILURE, {**FAILURE, "isolated": False, "kind": "observe"}],
        [{}, {**FAILURE, "kind": "bad"}, {**FAILURE, "point": "bad"}, {**FAILURE, "isolated": "maybe"}, {**FAILURE, "zz": 1}, 5]),
    "lifecycle_outcome": ("protocore.contracts.middleware", "LifecycleOutcome", [
        {}, {"verdict": "fail_run", "reason": "r", "approval_token": "t", "payload": {"a": 1}, "decided_by": "o", "failures": [FAILURE]},
    ], [{"verdict": "bad"}, {"failures": [{}]}, {"payload": []}, {"zz": 1}, 5]),
})


MV = {"sha256": "a" * 64, "byte_length": 3, "inline": "[1]"}
MANIFEST = {"attempt_id": "r/abc", "model": "m", "system_prompt": MV, "messages": {**MV, "inline": None, "blob_ref": "b1"}, "tools": MV, "extra": MV,
            "max_tokens": 10, "temperature": None, "tool_count": 0, "message_count": 1, "constants_sha256": "c", "request_sha256": "q",
            "identity": {"run_id": "r", "tenant_id": None}}
MODELS.update({
    "manifest_value": ("protocore.contracts.observability", "ManifestValue", [
        MV, {"sha256": "s", "byte_length": 0}, {**MV, "blob_ref": "x", "inline": None},
    ], [{}, {"sha256": "s"}, {**MV, "byte_length": "x"}, {**MV, "zz": 1}, 5]),
    "request_manifest": ("protocore.contracts.observability", "RequestManifest", [
        MANIFEST, {**MANIFEST, "temperature": 0.5, "provider_chain_position": 2, "provider_chain_model": "pm", "manifest_schema_version": 1, "identity": {}},
    ], [{}, {**MANIFEST, "system_prompt": {}}, {**MANIFEST, "max_tokens": "x"}, {**MANIFEST, "identity": []}, {**MANIFEST, "zz": 1}, 5]),
})


def exc_chain() -> dict[str, Any]:
    """Exceptions for the verdict helpers, built the same on both sides."""
    import errno
    import socket

    from protocore.contracts import llm

    def chained(outer, inner):
        outer.__cause__ = inner
        return outer

    def contextual(outer, inner):
        outer.__context__ = inner
        return outer

    class Verdict:
        def __init__(self, **kw):
            self.__dict__.update(kw)

    class WithClassified(llm.LLMProviderError):
        pass

    def with_verdict(verdict):
        err = llm.LLMProviderError("boom")
        err.classified = verdict
        return err

    reason = llm.ProviderFailureReason
    return {
        "timeout": TimeoutError("slow"),
        "timeout_empty": TimeoutError(),
        "refused": ConnectionRefusedError(errno.ECONNREFUSED, "no"),
        "reset": ConnectionResetError("reset"),
        "gaierror": socket.gaierror(-2, "name"),
        "oserror_unreach": OSError(errno.EHOSTUNREACH, "unreach"),
        "oserror_other": OSError(errno.ENOENT, "missing"),
        "oserror_no_errno": OSError("plain"),
        "value": ValueError("v"),
        "chain_cause": chained(RuntimeError("outer"), ConnectionRefusedError("inner")),
        "chain_context": contextual(RuntimeError("outer"), TimeoutError("ctx")),
        "chain_deep": chained(RuntimeError("a"), chained(RuntimeError("b"), chained(RuntimeError("c"), TimeoutError("deep")))),
        "chain_loop": (lambda a, b: (setattr(a, "__cause__", b), setattr(b, "__cause__", a), a)[2])(RuntimeError("a"), RuntimeError("b")),
        "chain_too_deep": (lambda e: e)(chained(*[RuntimeError(str(i)) for i in range(2)]) if False else _deep_chain(10)),
        "rate": llm.LLMRateLimitError("rl"),
        "ctx": llm.LLMContextWindowExceeded("ctxw"),
        "timeout_err": llm.LLMTimeoutError("t"),
        "idle": llm.LLMStreamIdleError("idle"),
        "provider": llm.LLMProviderError("p"),
        "base": llm.LLMError("b"),
        "v_pf": with_verdict(llm.ProviderFailure(reason=reason.rate_limit, retryable=True)),
        "v_obj": with_verdict(Verdict(reason="auth", retryable=False, provider_message="denied")),
        "v_enum": with_verdict(Verdict(reason=reason.timeout, retry_after_seconds=2.5, should_fallback=True)),
        "v_bad_reason": with_verdict(Verdict(reason="nonsense", retryable=True)),
        "v_no_reason": with_verdict(Verdict(retryable=True)),
        "v_none_reason": with_verdict(Verdict(reason=None)),
        "v_retry_str": with_verdict(Verdict(reason="timeout", retry_after_seconds="3")),
        "v_retry_bad": with_verdict(Verdict(reason="timeout", retry_after_seconds="abc")),
        "v_retry_neg": with_verdict(Verdict(reason="timeout", retry_after_seconds=-1)),
        "v_retry_bool": with_verdict(Verdict(reason="timeout", retry_after_seconds=True)),
        "v_msg_nonstr": with_verdict(Verdict(reason="timeout", provider_message=5)),
        "v_flag_nonbool": with_verdict(Verdict(reason="timeout", retryable=1)),
        "v_permanent": with_verdict(Verdict(reason="auth")),
        "v_dict": with_verdict({"reason": "timeout"}),
    }


def _deep_chain(n):
    err = TimeoutError("bottom")
    for i in range(n):
        outer = RuntimeError(str(i))
        outer.__cause__ = err
        err = outer
    return err


def calls_matrix(out: dict[str, Any]) -> None:
    from protocore.contracts import llm

    def verdict(v):
        return None if v is None else ["pf", v.reason.value, v.retryable, v.should_fallback, v.retry_after_seconds,
                                       v.provider_message, type(v).__name__]

    cases = exc_chain()
    for name, exc in cases.items():
        out[f"llm.classify.{name}"] = call(lambda e=exc: verdict(llm.classify_transport_exception(e)))
        out[f"llm.provider_failure_of.{name}"] = call(lambda e=exc: verdict(llm.provider_failure_of(e)))
        out[f"llm.transport_failure.{name}"] = call(lambda e=exc: verdict(llm._transport_failure(e)))
    out["llm.provider_failure_of.identity"] = call(lambda: (lambda e: llm.provider_failure_of(e) is e.classified)(cases["v_pf"]))
    for value in (None, True, False, 0, 1, 2.5, -1, 0.0, "3", "abc", "", " 4 ", "nan", "inf", "-inf", [], {}, b"1",
                  float("nan"), float("inf"), 10**30, 1e-300):
        out[f"llm.positive_seconds.{value!r}"] = call(lambda v=value: llm._positive_seconds(v))
    out["llm.consts"] = call(lambda: (llm._CAUSE_CHAIN_DEPTH, sorted(llm._UNREACHABLE_ERRNOS),
                                      sorted((k.__name__, v.value) for k, v in llm._FAILURE_BY_TYPE.items())))
    out["llm.consts.types"] = call(lambda: (type(llm._UNREACHABLE_ERRNOS).__name__, type(llm._FAILURE_BY_TYPE).__name__))
    for name in ("PROVIDER_ADVANCE_REASONS", "PERMANENT_FAILURE_REASONS", "SURFACE_INDEPENDENT_FAILURE_REASONS"):
        out[f"llm.{name}"] = call(lambda n=name: sorted(r.value for r in getattr(llm, n)))
    from protocore.contracts import tool_registry as tr

    out["tool_registry.TOOL_GROUP_LOADS"] = call(lambda: (tr.TOOL_GROUP_LOADS, type(tr.TOOL_GROUP_LOADS).__name__))


def recovery_matrix(out: dict[str, Any]) -> None:
    """``RecoveryBudget`` (a mutable slotted dataclass) and the re-drive decision."""
    import dataclasses
    import pickle

    from protocore.contracts import recovery as rc
    from protocore.contracts.llm import ProviderFailure
    from protocore.contracts.outcome import RunCause, RunOutcome

    B = rc.RecoveryBudget
    out["rc.fields"] = call(lambda: [(f.name, f.init, f.default is dataclasses.MISSING,
                                      f.default_factory is dataclasses.MISSING) for f in dataclasses.fields(B)])
    out["rc.params"] = call(lambda: (B.__dataclass_params__.frozen, B.__dataclass_params__.eq))
    out["rc.default"] = call(lambda: dataclasses.asdict(B()))
    out["rc.slots"] = call(lambda: tuple(B.__slots__))
    out["rc.no_new_attr"] = call(lambda: setattr(B(), "other", 1))
    out["rc.kw"] = call(lambda: dataclasses.asdict(B(max_attempts=3, max_seconds=60.0)))
    out["rc.bad_kw"] = call(lambda: B(nope=1))
    out["rc.hash"] = call(lambda: hash(B()))
    out["rc.eq"] = call(lambda: (B() == B(), B(max_attempts=1) == B(), B() == object()))
    out["rc.repr"] = call(lambda: repr(B(max_attempts=2)))
    out["rc.pickle"] = call(lambda: pickle.loads(pickle.dumps(B(max_attempts=2, attempts=1, by_kind={"a": 1}))) ==
                            B(max_attempts=2, attempts=1, by_kind={"a": 1}))
    out["rc.remaining"] = call(lambda: (B().remaining_attempts, B(max_attempts=3).remaining_attempts,
                                        B(max_attempts=3, attempts=5).remaining_attempts,
                                        B(max_attempts=3, attempts=1).remaining_attempts))
    out["rc.elapsed"] = call(lambda: (B().elapsed(100.0), B(started_at=10.0).elapsed(25.5), B(started_at=10.0).elapsed(5.0)))
    out["rc.permits"] = call(lambda: (
        B().permits(), B(max_attempts=1).permits(), B(max_attempts=1, attempts=1).permits(0.0),
        B(max_seconds=10.0, started_at=0.0).permits(5.0), B(max_seconds=10.0, started_at=0.0).permits(11.0),
        B(max_seconds=10.0, started_at=0.0).permits(5.0, wait_seconds=6.0),
        B(max_seconds=10.0, started_at=0.0).permits(5.0, wait_seconds=5.0), B(max_seconds=10.0).permits(99.0)))
    b = B(max_attempts=2)
    out["rc.draw"] = call(lambda: [b.draw("transient_retry", 100.0), b.draw(rc.RecoveryKind.chain_advance, 101.0),
                                   b.draw("x", 102.0), dataclasses.asdict(b), b.spent_on("transient_retry"),
                                   b.spent_on(rc.RecoveryKind.chain_advance), b.spent_on("none")])
    b.settle()
    out["rc.settle"] = call(lambda: dataclasses.asdict(b))
    out["rc.draw_unbounded"] = call(lambda: (lambda x: [x.draw("a", 1.0) for _ in range(5)] + [x.attempts])(B()))
    out["rc.draw_wall"] = call(lambda: (lambda x: [x.draw("a", 0.0), x.draw("a", 5.0), x.draw("a", 11.0), x.attempts])(
        B(max_seconds=10.0)))
    out["rc.draw_now_none"] = call(lambda: (lambda x: (x.draw("a"), x.started_at is not None))(B()))
    out["rc.to_dict"] = call(lambda: B(max_attempts=2, attempts=1, by_kind={"a": 1}, started_at=5.0).to_dict())
    out["rc.to_dict.copy"] = call(lambda: (lambda x: x.to_dict()["by_kind"] is not x.by_kind)(B(by_kind={"a": 1})))
    for n, raw in enumerate([None, 5, "x", [], {}, {"max_attempts": 3, "max_seconds": 4, "attempts": 2,
                                                     "by_kind": {"a": 1, "b": -1, "c": True, 5: 2}, "started_at": 9},
                             {"max_attempts": True, "max_seconds": -1, "attempts": "x", "by_kind": []},
                             {"max_attempts": 2.0, "max_seconds": float("inf"), "attempts": 1.5},
                             {"max_attempts": -1, "started_at": 0}]):
        out[f"rc.from_dict.{n}"] = call(lambda r=raw: (lambda x: None if x is None else dataclasses.asdict(x))(B.from_dict(r)))
    for v in (None, 0, 3, -1, True, 2.5, 3.0, "4", 10**20, float("nan")):
        out[f"rc.optional_count.{v!r}"] = call(lambda v=v: rc._optional_count(v))
        out[f"rc.optional_seconds.{v!r}"] = call(lambda v=v: rc._optional_seconds(v))
        out[f"rc.is_count.{v!r}"] = call(lambda v=v: rc._is_count(v))
    out["rc.now"] = call(lambda: (rc._now(5.0), isinstance(rc._now(None), float)))

    class Rc:
        recovery_budget_max_attempts = 4
        recovery_budget_max_seconds = 30
        recovery_overflow_redrive_max_attempts = 1
        recovery_redrive_backoff_base_seconds = 2.0
        recovery_redrive_backoff_max_seconds = 20.0

    out["rc.mint"] = call(lambda: dataclasses.asdict(rc.mint_recovery_budget(Rc())))
    out["rc.mint.empty"] = call(lambda: dataclasses.asdict(rc.mint_recovery_budget(object())))
    out["rc.mint.bad"] = call(lambda: dataclasses.asdict(rc.mint_recovery_budget(type("R", (), {
        "recovery_budget_max_attempts": True, "recovery_budget_max_seconds": -1})())))
    out["rc.consts"] = call(lambda: (sorted(rc.OUTAGE_FAILURE_REASONS), sorted(rc._OUTAGE_KINDS), rc._OVERFLOW_KIND,
                                     type(rc.OUTAGE_FAILURE_REASONS).__name__))
    pf = ProviderFailure
    causes = {
        "none": None,
        "overflow_kind": RunCause(kind="llm_context_window_exceeded"),
        "overflow_reason": RunCause(kind="x", failure=pf(reason="context_overflow", retryable=False)),
        "rate_kind": RunCause(kind="llm_rate_limit"), "timeout_kind": RunCause(kind="llm_timeout"),
        "idle_kind": RunCause(kind="llm_stream_idle"), "other_kind": RunCause(kind="internal_error"),
        "rate_failure": RunCause(kind="x", failure=pf(reason="rate_limit", retryable=True)),
        "rate_not_retryable": RunCause(kind="x", failure=pf(reason="rate_limit", retryable=False)),
        "auth": RunCause(kind="x", failure=pf(reason="auth", retryable=True)),
        "retry_after": RunCause(kind="x", failure=pf(reason="overloaded", retryable=True, retry_after_seconds=17.5)),
        "retry_after_small": RunCause(kind="x", failure=pf(reason="timeout", retryable=True, retry_after_seconds=0.5)),
        "connection": RunCause(kind="x", failure=pf(reason="connection", retryable=True)),
        "budget": RunCause(kind="x", failure=pf(reason="budget", retryable=True)),
    }
    for name, cause in causes.items():
        for outcome in (RunOutcome.failed, RunOutcome.completed, RunOutcome.wound_down):
            out[f"rc.recoverable.{name}.{outcome.value}"] = call(lambda c=cause, o=outcome: rc.recoverable_after(
                o, c, B(max_attempts=4, max_seconds=30.0), Rc(), now=1.0))
        out[f"rc.recoverable.{name}.spent"] = call(lambda c=cause: rc.recoverable_after(
            RunOutcome.failed, c, (lambda x: (x.draw("redrive", 0.0), x.draw("redrive", 0.0), x)[2])(B()), Rc(), now=1.0))
        out[f"rc.recoverable.{name}.overflow_spent"] = call(lambda c=cause: rc.recoverable_after(
            RunOutcome.failed, c, (lambda x: (x.draw("overflow_redrive", 0.0), x)[1])(B()), Rc(), now=1.0))
        out[f"rc.recoverable.{name}.wall"] = call(lambda c=cause: rc.recoverable_after(
            RunOutcome.failed, c, B(max_seconds=5.0, started_at=0.0), Rc(), now=3.0))
        out[f"rc.recoverable.{name}.exhausted"] = call(lambda c=cause: rc.recoverable_after(
            RunOutcome.failed, c, B(max_attempts=1, attempts=1), Rc(), now=1.0))
        out[f"rc.recoverable.{name}.bare_rc"] = call(lambda c=cause: rc.recoverable_after(
            RunOutcome.failed, c, B(), object(), now=1.0))
        out[f"rc.recoverable.{name}.no_now"] = call(lambda c=cause: rc.recoverable_after(
            RunOutcome.failed, c, B(), Rc()))


def middleware_matrix(out: dict[str, Any]) -> None:
    import dataclasses
    import pickle

    from protocore.contracts import middleware as mw
    from protocore.contracts.types import HookEvent

    for name in ("BLOCKING_VERDICTS", "FAIL_CLOSED_KINDS", "FAIL_ISOLATED_KINDS"):
        value = getattr(mw, name)
        out[f"mw.{name}"] = call(lambda v=value: (type(v).__name__, sorted(m.value for m in v),
                                                  all(type(m).__name__ in ("LifecycleVerdict", "RegistrationKind") for m in v)))
    out["mw.ANY_SCOPE"] = call(lambda: (type(mw.ANY_SCOPE).__name__, mw.ANY_SCOPE == mw.LifecycleScope(), mw.ANY_SCOPE.model_dump()))

    class Ctx:
        def __init__(self, t, s, r):
            self.tenant_id, self.session_id, self.run_id = t, s, r

    ctx = mw.LifecycleContext(point=HookEvent.pre_tool_use, run_id="r", session_id="s", tenant_id="t", payload={"a": 1})
    for n, scope in enumerate([{}, {"tenant_id": "t"}, {"tenant_id": "x"}, {"session_id": "s", "run_id": "r"},
                               {"session_id": "s", "run_id": "no"}, {"tenant_id": "t", "session_id": "s", "run_id": "r"}]):
        out[f"mw.matches.{n}"] = call(lambda sc=scope: mw.LifecycleScope(**sc).matches(ctx))
        out[f"mw.matches.duck.{n}"] = call(lambda sc=scope: mw.LifecycleScope(**sc).matches(Ctx("t", "s", "r")))
    out["mw.matches.bad"] = call(lambda: mw.LifecycleScope(tenant_id="t").matches(object()))
    out["mw.matches.none_attrs"] = call(lambda: mw.LifecycleScope().matches(object()))
    swapped = ctx.with_payload({"b": [2]})
    out["mw.with_payload"] = call(lambda: (swapped.payload, swapped.run_id, swapped.point.value, ctx.payload, type(swapped).__name__))
    out["mw.with_payload.copy"] = call(lambda: (lambda src: (lambda c: (c.payload == src, c.payload is not src))(ctx.with_payload(src)))({"k": 1}))
    out["mw.with_payload.pairs"] = call(lambda: ctx.with_payload([("a", 1)]).payload)
    out["mw.with_payload.bad"] = call(lambda: ctx.with_payload(5))
    out["mw.allowed"] = call(lambda: (mw.LifecycleOutcome().allowed, mw.LifecycleOutcome(verdict="deny").allowed,
                                      mw.LifecycleOutcome(verdict=mw.LifecycleVerdict.allow).allowed))
    out["mw.allowed.assign"] = call(lambda: setattr(mw.LifecycleOutcome(), "allowed", True))

    R = mw.LifecycleRegistration
    def h(c):
        return None
    out["mw.reg.fields"] = call(lambda: [(f.name, f.init, f.compare, f.default is dataclasses.MISSING) for f in dataclasses.fields(R)])
    out["mw.reg.params"] = call(lambda: (R.__dataclass_params__.frozen, R.__dataclass_params__.eq, R.__dataclass_params__.order))
    r = R(point=HookEvent.pre_tool_use, kind=mw.RegistrationKind.decide, owner="o", handler=h)
    out["mw.reg.defaults"] = call(lambda: (r.scope == mw.ANY_SCOPE, r.scope is mw.ANY_SCOPE, r.priority, r.timeout_s, r.seq, r.handler is h))
    out["mw.reg.fail_closed"] = call(lambda: [R(HookEvent.pre_tool_use, k, "o", h).fail_closed for k in mw.RegistrationKind])
    out["mw.reg.eq"] = call(lambda: (r == R(HookEvent.pre_tool_use, mw.RegistrationKind.decide, "o", h),
                                     r == R(HookEvent.pre_tool_use, mw.RegistrationKind.decide, "o", h, seq=9),
                                     r == R(HookEvent.pre_tool_use, mw.RegistrationKind.decide, "o", lambda c: 1),
                                     r == R(HookEvent.pre_tool_use, mw.RegistrationKind.observe, "o", h), r == object()))
    out["mw.reg.hash"] = call(lambda: hash(r) == hash(R(HookEvent.pre_tool_use, mw.RegistrationKind.decide, "o", h)))
    out["mw.reg.frozen"] = call(lambda: setattr(r, "owner", "x"))
    out["mw.reg.repr.head"] = call(lambda: repr(r).split("(")[0])
    out["mw.reg.kw_only_error"] = call(lambda: R(HookEvent.pre_tool_use))
    out["mw.reg.replace"] = call(lambda: dataclasses.replace(r, priority=5).priority)
    out["mw.reg.pickle"] = call(lambda: pickle.loads(pickle.dumps(R(HookEvent.pre_tool_use, mw.RegistrationKind.decide, "o", len))) ==
                                R(HookEvent.pre_tool_use, mw.RegistrationKind.decide, "o", len))

    D = mw.LifecycleDisposer
    calls = []
    d = D(lambda: calls.append(1) or True, owner="o", point=HookEvent.pre_tool_use)
    out["mw.disposer.new"] = call(lambda: (d.disposed, d.owner, d.point.value, repr(d)))
    out["mw.disposer.first"] = call(lambda: (d(), d.disposed, d(), d(), len(calls), repr(d)))
    out["mw.disposer.false_remove"] = call(lambda: (lambda x: (x(), x(), x.disposed))(D(lambda: False, owner="o", point=HookEvent.pre_tool_use)))
    def boom():
        raise RuntimeError("boom")
    out["mw.disposer.raises"] = call(lambda: (lambda x: (_raise_of(x), x.disposed, x()))(D(boom, owner="o", point=HookEvent.pre_tool_use)))
    out["mw.disposer.positional"] = call(lambda: D(lambda: True, "o", HookEvent.pre_tool_use))
    out["mw.disposer.missing"] = call(lambda: D(lambda: True, owner="o"))
    out["mw.disposer.slots"] = call(lambda: tuple(sorted(D.__slots__)))
    out["mw.disposer.set_owner"] = call(lambda: (setattr(d, "owner", "z"), d.owner)[1])
    out["mw.disposer.set_disposed"] = call(lambda: setattr(d, "disposed", False))
    out["mw.disposer.new_attr"] = call(lambda: setattr(d, "zz", 1))
    out["mw.disposer.eq"] = call(lambda: (d == d, d == D(lambda: True, owner="o", point=HookEvent.pre_tool_use)))
    out["mw.disposer.bad_point_repr"] = call(lambda: repr(D(lambda: True, owner="o", point="x")))


def _raise_of(fn):
    try:
        fn()
    except RuntimeError as error:
        return str(error)
    return "no"


def observability_matrix(out: dict[str, Any]) -> None:
    import dataclasses
    import hashlib

    from protocore.contracts import observability as ob
    from protocore.contracts.llm import LLMObservabilityContext, LLMRequest
    from protocore.contracts.types import Message, MessageRole, TextBlock, ToolDefinition

    out["ob.consts"] = call(lambda: (ob.MANIFEST_VALUE_SLOTS, ob.REQUEST_MANIFEST_SCHEMA_KEY, ob.REQUEST_MANIFEST_SCHEMA_VERSION,
                                     type(ob._MODEL_VISIBLE_MESSAGE_FIELDS).__name__, sorted(ob._MODEL_VISIBLE_MESSAGE_FIELDS)))

    @dataclasses.dataclass
    class Point:
        x: int

    class Model(pydantic.BaseModel):
        a: int = 1

    class Weird:
        pass

    values = {"dict": {"b": 1, "a": [1, 2, {"z": None}]}, "unicode": {"k": "\u00e9\u4e2d"}, "float": [1.5, 1e20, -0.0], "nan": [float("nan")],
              "inf": float("inf"), "set": {3, 1, 2}, "frozenset": frozenset({"b", "a"}), "tuple": (1, (2, 3)), "dataclass": Point(3),
              "model": Model(), "model_in_list": [Model(a=2)], "weird": Weird(), "bytes": b"abc", "str": "plain", "none": None, "bool": True,
              "int_keys": {1: "a", 2: "b"}, "mixed_keys": {"a": 1, 2: 2}, "nested_set": {"s": {2, 1}}, "datetime": __import__("datetime").date(2026, 1, 2),
              "range": range(3), "empty": {}, "deep": [[[[[]]]]], "text_with_quote": 'a"b\n\\'}
    for name, value in values.items():
        out[f"ob.canonical_bytes.{name}"] = call(lambda v=value: ob.canonical_bytes(v))
        out[f"ob.digest_of.{name}"] = call(lambda v=value: ob.digest_of(v))
        out[f"ob.json_default.{name}"] = call(lambda v=value: ob._json_default(v))
    out["ob.canonical_bytes.type"] = call(lambda: type(ob.canonical_bytes({})).__name__)
    out["ob.digest.type"] = call(lambda: (type(ob.digest_of(1)).__name__, len(ob.digest_of(1)), ob.digest_of({}) == hashlib.sha256(b"{}").hexdigest()))
    out["ob.constants_digest"] = call(lambda: (ob.constants_digest(Model()), ob.constants_digest(Model(a=2))))
    out["ob.constants_digest.bad"] = call(lambda: ob.constants_digest({"a": 1}))

    sys_msg = Message(role=MessageRole.system, content_blocks=[TextBlock(text="rules")], metadata={"m": 1})
    user = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    asst = Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="ok")], reasoning_content="why")
    out["ob.model_visible"] = call(lambda: [ob.model_visible(m) for m in (sys_msg, user, asst)])
    out["ob.model_visible.bad"] = call(lambda: ob.model_visible("x"))
    out["ob.system_payload"] = call(lambda: [ob._system_prompt_payload(c) for c in ([], [sys_msg], [sys_msg, sys_msg, user, sys_msg], [user, sys_msg], (sys_msg,))])
    out["ob.system_payload.bad"] = call(lambda: ob._system_prompt_payload(5))

    def tool(n):
        return ToolDefinition(name=n, description="d", parameters={})

    def request(**kw):
        base = dict(model="m", messages=[sys_msg, user], tools=[tool("T")], max_tokens=50, extra={"k": [1, 2]})
        base.update(kw)
        return LLMRequest(**base)

    reqs = {
        "basic": request(), "temperature": request(temperature=0.25), "no_tools": request(tools=[]), "no_messages": request(messages=[]),
        "extra_empty": request(extra={}), "observability": request(observability=LLMObservabilityContext(tenant_id="t", run_id="r")),
        "obs_partial": request(observability=LLMObservabilityContext(run_id="r", cache_key="ck")), "obs_empty": request(observability=LLMObservabilityContext()),
        "long": request(messages=[sys_msg, user, asst] * 30, tools=[tool(f"T{i}") for i in range(20)]),
        "unicode": request(messages=[Message(role=MessageRole.user, content_blocks=[TextBlock(text="\u00e9\u4e2d\U0001f600")])]),
    }
    for name, req in reqs.items():
        out[f"ob.request_digest.{name}"] = call(lambda r=req: ob.request_digest(r))
        for limit in (0, 10, 100, 100000):
            out[f"ob.build.{name}.{limit}"] = call(lambda r=req, lim=limit: (lambda m, b: [m.model_dump(mode="json"), m.manifest_id, {k: v.decode() for k, v in b.items()},
                                                                                     type(b).__name__, [type(v).__name__ for v in b.values()]])(
                *ob.build_request_manifest(request=r, attempt_scope="run/turn", constants_sha256="cs", inline_value_max_bytes=lim)))
    out["ob.build.chain"] = call(lambda: ob.build_request_manifest(request=reqs["basic"], attempt_scope="s", constants_sha256="c", inline_value_max_bytes=5,
                                                                   provider_chain_position=2, provider_chain_model="pm")[0].model_dump(mode="json"))
    out["ob.build.negative"] = call(lambda: ob.build_request_manifest(request=reqs["basic"], attempt_scope="s", constants_sha256="c", inline_value_max_bytes=-1))
    out["ob.build.positional"] = call(lambda: ob.build_request_manifest(reqs["basic"], "s", "c", 1))
    out["ob.build.missing"] = call(lambda: ob.build_request_manifest(request=reqs["basic"]))
    out["ob.build.type_of_manifest"] = call(lambda: type(ob.build_request_manifest(request=reqs["basic"], attempt_scope="s", constants_sha256="c",
                                                                                   inline_value_max_bytes=5)[0]).__name__)
    out["ob.build.identity_obj"] = call(lambda: type(ob.build_request_manifest(request=reqs["observability"], attempt_scope="s", constants_sha256="c",
                                                                               inline_value_max_bytes=5)[0].identity).__name__)
    out["ob.manifest_value"] = call(lambda: [ob._manifest_value(p, inline_max_bytes=lim) for p in ({"a": 1}, [], "x" * 20) for lim in (0, 5, 100)])
    out["ob.manifest_value.bad"] = call(lambda: ob._manifest_value(Weird(), inline_max_bytes=5))
    out["ob.manifest_value.positional"] = call(lambda: ob._manifest_value({}, 5))

    man, _ = ob.build_request_manifest(request=reqs["observability"], attempt_scope="s", constants_sha256="c", inline_value_max_bytes=3)
    out["ob.manifest_id"] = call(lambda: (man.manifest_id, hashlib.sha256(man.identity_bytes()).hexdigest() == man.manifest_id, type(man.identity_bytes()).__name__))
    out["ob.manifest_id.assign"] = call(lambda: setattr(man, "manifest_id", "x"))
    out["ob.is_inline"] = call(lambda: (man.system_prompt.is_inline, man.messages.is_inline, ob.ManifestValue(sha256="s", byte_length=0, inline="").is_inline))
    refs = man.with_blob_refs({"messages": "blob://m", "tools": "blob://t"})
    out["ob.with_blob_refs"] = call(lambda: (refs.messages.blob_ref, refs.tools.blob_ref, refs.system_prompt.blob_ref, refs.manifest_id == man.manifest_id,
                                             refs == man, man.messages.blob_ref, type(refs).__name__, type(refs.messages).__name__))
    out["ob.with_blob_refs.unknown"] = call(lambda: man.with_blob_refs({"nope": "x", "also": "y", "messages": "z"}))
    out["ob.with_blob_refs.empty"] = call(lambda: man.with_blob_refs({}) == man)
    out["ob.with_blob_refs.pairs"] = call(lambda: man.with_blob_refs([("messages", "x")]))
    out["ob.with_blob_refs.nonstr"] = call(lambda: man.with_blob_refs({1: "x"}))
    out["ob.with_blob_refs.fields_set"] = call(lambda: sorted(man.with_blob_refs({"messages": "z"}).model_fields_set))

    for n, ref in enumerate([{"manifest_schema_version": 1}, {"manifest_schema_version": 0}, {"manifest_schema_version": 2}, {"manifest_schema_version": True},
                             {"manifest_schema_version": "1"}, {"manifest_schema_version": 1.0}, {"manifest_schema_version": None}, {}, [], "x", None,
                             {"manifest_schema_version": -3}, {"manifest_schema_version": 10**30}, man.model_dump(), types_mapping()]):
        out[f"ob.schema.{n}"] = call(lambda r=ref: ob.read_manifest_schema_version(r))
    out["ob.schema.error_class"] = call(lambda: (issubclass(ob.ManifestSchemaError, ValueError), _schema_error_type()))


def types_mapping():
    import types

    return types.MappingProxyType({"manifest_schema_version": 1})


def _schema_error_type():
    from protocore.contracts import observability as ob

    try:
        ob.read_manifest_schema_version({})
    except Exception as error:  # noqa: BLE001
        return type(error).__name__, type(error).__module__ if False else None
    return None


def run_state_matrix(out: dict[str, Any]) -> None:
    """``RunScopedState`` and its record dataclasses: a mutable dataclass shared by reference."""
    import asyncio
    import dataclasses

    from protocore.contracts import run_state as rs

    S = rs.RunScopedState

    class Constants:
        max_subagent_runs_per_tree = 7
        max_total_tokens_per_tree = 900
        max_concurrent_subagents_per_tree = 3

    out["rs.fields"] = call(lambda: [(f.name, f.init, f.repr, f.compare, f.kw_only,
                                      f.default is dataclasses.MISSING, f.default_factory is dataclasses.MISSING)
                                     for f in dataclasses.fields(S)])
    out["rs.params"] = call(lambda: (S.__dataclass_params__.frozen, S.__dataclass_params__.eq, S.__dataclass_params__.order))
    out["rs.is_dataclass"] = call(lambda: (dataclasses.is_dataclass(S), dataclasses.is_dataclass(S())))
    out["rs.match_args"] = call(lambda: S.__match_args__)
    out["rs.module"] = call(lambda: (S.__module__, S.__name__, S.__qualname__))
    s = S()
    out["rs.default.dump"] = call(lambda: {f.name: plain(getattr(s, f.name)) for f in dataclasses.fields(S)
                                           if f.name != "tool_call_soft_cap_state"})
    out["rs.default.soft_state"] = call(lambda: dataclasses.asdict(s.tool_call_soft_cap_state))
    out["rs.default.soft_state_type"] = call(lambda: type(s.tool_call_soft_cap_state).__name__)
    out["rs.default.independent"] = call(lambda: (S().host is not S().host, S().satisfied_preconditions is not
                                                  S().satisfied_preconditions,
                                                  S().tool_call_soft_cap_state is not S().tool_call_soft_cap_state))
    event, lock, host = asyncio.Event(), object(), {"k": 1}
    t = S(cancel_event=event, tool_shared_state_lock=lock, host=host, root_run_id="r", rc="rc",
          satisfied_preconditions={"a"}, session_grants=[1])
    out["rs.identity"] = call(lambda: (t.cancel_event is event, t.tool_shared_state_lock is lock, t.host is host,
                                       t.rc == "rc"))
    out["rs.positional"] = call(lambda: (S("rc", "root").rc, S("rc", "root").root_run_id))
    out["rs.too_many_args"] = call(lambda: S(*range(21)))
    out["rs.unknown_kw"] = call(lambda: S(nope=1))
    out["rs.dup_kw"] = call(lambda: S("rc", rc="x"))
    t.host["added"] = 2
    out["rs.container_live"] = call(lambda: (host, t.host is host))
    t.satisfied_preconditions.add("b")
    out["rs.set_live"] = call(lambda: sorted(t.satisfied_preconditions))
    t.root_run_id = "other"
    t.new_attribute = 5
    out["rs.assign"] = call(lambda: (t.root_run_id, t.new_attribute))
    out["rs.assign_any"] = call(lambda: setattr(t, "cancel_event", None) or t.cancel_event)
    out["rs.delattr_field"] = call(lambda: delattr(S(), "rc"))
    out["rs.eq"] = call(lambda: (S(root_run_id="a") == S(root_run_id="a"), S(root_run_id="a") == S(root_run_id="b"),
                                 S() != S(), S() == object()))
    out["rs.hash"] = call(lambda: hash(S()))
    out["rs.repr.head"] = call(lambda: repr(S(root_run_id="x")).split("(")[0])
    out["rs.repr.fields"] = call(lambda: repr(S(root_run_id="x", host={"a": 1}))[:80])
    out["rs.pickle"] = call(lambda: (lambda r: (r == S(root_run_id="p", host={"a": 1}), type(r).__name__))(
        __import__("pickle").loads(__import__("pickle").dumps(S(root_run_id="p", host={"a": 1})))))
    out["rs.copy"] = call(lambda: (lambda c: (c == t, c is not t, c.host is t.host))(__import__("copy").copy(t)))
    out["rs.deepcopy"] = call(lambda: (lambda c: (c.root_run_id, c.host == t.host, c.host is not t.host))(
        __import__("copy").deepcopy(S(root_run_id="d", host={"a": 1}))))
    out["rs.replace"] = call(lambda: dataclasses.replace(S(root_run_id="a"), root_run_id="b").root_run_id)
    out["rs.pydantic_field"] = call(lambda: (lambda M: (M(state=s).state is s, M.model_validate({"state": s}).state is s,
                                                        str(_refusal(lambda: M(state={}))) ))(_state_model()))
    out["rs.subclass"] = call(lambda: (lambda C: (type(C()).__name__, isinstance(C(), S), C(root_run_id="q").root_run_id))(
        type("Sub", (S,), {})))
    # the record dataclasses
    out["rs.streaks"] = call(lambda: (rs.ConsecutiveErrorStreak(), rs.SignatureStreak("s", 2), rs.ToolStreak("t", 3)))
    out["rs.streak.mutable"] = call(lambda: (lambda x: (setattr(x, "count", 5), x.count)[1])(rs.ToolStreak()))
    out["rs.copy_streak"] = call(lambda: (lambda a: (rs._copy_streak(a) == a, rs._copy_streak(a) is not a,
                                                     rs._copy_streak(None)))(rs.SignatureStreak("s", 2)))
    for value in (0, 1, -1, True, False, 3.0, "1", None, 10**20):
        out[f"rs.is_count.{value!r}"] = call(lambda v=value: rs._is_count(v))
    # methods
    u = S()
    led = u.ensure_run_work_ledger(Constants())
    out["rs.ledger"] = call(lambda: (u.ensure_run_work_ledger(Constants()) is led, u.run_work_ledger is led))
    out["rs.budget_none"] = call(lambda: S().subagent_tree_budget)
    b = u.ensure_subagent_tree_budget(4)
    out["rs.budget"] = call(lambda: (b.capacity, u.ensure_subagent_tree_budget(9) is b, u.subagent_tree_budget is b))
    out["rs.recovery_none"] = call(lambda: S().recovery_budget)
    v = S(consecutive_error=rs.ConsecutiveErrorStreak(tool_name="Write", count=3),
          transport_down=rs.SignatureStreak(signature="B", count=2), transport_down_injection_pending=True,
          string_type=rs.ToolStreak(tool_name="Write", count=2))
    alock = asyncio.Lock()
    v.tool_call_soft_cap_state.lock = alock
    v.tool_call_soft_cap_state.counts["Write"] = 5
    ledger, budget = v.ensure_run_work_ledger(Constants()), v.ensure_subagent_tree_budget(2)
    v.clear_run_scoped_streaks()
    out["rs.clear"] = call(lambda: (v.consecutive_error, v.transport_down, v.transport_down_injection_pending,
                                    v.string_type, v.tool_call_soft_cap_state.counts,
                                    v.tool_call_soft_cap_state.lock is alock, v.run_work_ledger is ledger,
                                    v.subagent_tree_budget is budget, type(v.tool_call_soft_cap_state).__name__))
    w = S(consecutive_error=rs.ConsecutiveErrorStreak(tool_name="Bash", count=1), satisfied_preconditions={"A:r"})
    w.tool_call_soft_cap_state.counts["Bash"] = 1
    saved = w.transcript_state()
    out["rs.saved"] = call(lambda: dataclasses.asdict(saved))
    out["rs.saved.type"] = call(lambda: type(saved).__name__)
    w.consecutive_error = rs.ConsecutiveErrorStreak(tool_name="Bash", count=9)
    w.satisfied_preconditions.add("A:o")
    w.tool_call_soft_cap_state.counts["Bash"] = 9
    w.transport_down_injection_pending = True
    w.restore_transcript_state(saved)
    out["rs.restored"] = call(lambda: (w.consecutive_error, sorted(w.satisfied_preconditions),
                                       w.tool_call_soft_cap_state.counts, w.transport_down_injection_pending))
    out["rs.restore.copies"] = call(lambda: (w.consecutive_error is not saved.consecutive_error,
                                             w.satisfied_preconditions is not saved.satisfied_preconditions))
    x = S()
    xl = x.ensure_run_work_ledger(Constants())
    xl.charge_tokens(input_tokens=10, output_tokens=5)
    x.ensure_subagent_tree_budget(3)
    out["rs.snapshot"] = call(lambda: x.to_snapshot())
    out["rs.snapshot.empty"] = call(lambda: S().to_snapshot())
    y = S()
    y.apply_snapshot(x.to_snapshot())
    out["rs.apply"] = call(lambda: (y.run_work_ledger.to_snapshot()["tokens_charged"], y.subagent_tree_budget.capacity,
                                    y.subagent_tree_budget.in_use, type(y.run_work_ledger).__name__,
                                    type(y.subagent_tree_budget).__name__))
    live = S()
    live_budget = live.ensure_subagent_tree_budget(5)
    live.apply_snapshot({"subagent_tree_budget": {"capacity": 2, "in_use": 1}})
    out["rs.apply.live_kept"] = call(lambda: (live.subagent_tree_budget is live_budget, live.subagent_tree_budget.capacity))
    for n, payload in enumerate([None, "not a mapping", {}, {"run_work_ledger": None, "subagent_tree_budget": None},
                                 {"subagent_tree_budget": {"capacity": True, "in_use": 0}},
                                 {"subagent_tree_budget": {"capacity": -1, "in_use": 0}},
                                 {"subagent_tree_budget": {"capacity": 2.0}}, {"subagent_tree_budget": []},
                                 {"run_work_ledger": []}, {"recovery_budget": 5}]):
        z = S()
        out[f"rs.apply.nothing.{n}"] = call(lambda z=z, p=payload: (z.apply_snapshot(p), z.run_work_ledger,
                                                                   z.subagent_tree_budget, z.recovery_budget)[1:])
    z = S()
    z.apply_snapshot({"run_work_ledger": {"max_child_runs": 2, "max_tokens": 3},
                      "subagent_tree_budget": {"capacity": 1, "in_use": 0}})
    out["rs.apply.types"] = call(lambda: (type(z.run_work_ledger).__name__, type(z.subagent_tree_budget).__name__))
    out["rs.inventory"] = call(lambda: sorted(set(S().to_snapshot()) - {f.name for f in dataclasses.fields(S)}))


def _refusal(fn):
    try:
        fn()
    except pydantic.ValidationError as error:
        return ["ValidationError", error.error_count(), error.errors(include_url=False)[0]["type"]]
    except BaseException as error:  # noqa: BLE001
        return [type(error).__name__]
    return "accepted"


def _state_model():
    from protocore.contracts.run_state import RunScopedState

    class Holder(pydantic.BaseModel):
        state: RunScopedState

    return Holder


def check_origin() -> None:
    import protocore

    here = Path(protocore.__file__).resolve()
    from protocore.contracts.tool_registry import ToolGroup

    pydantic_model = issubclass(ToolGroup, pydantic.BaseModel)
    if len(sys.argv) > 1:
        tree = Path(sys.argv[1]).resolve()
        if tree not in here.parents or not pydantic_model:
            sys.exit(f"the pin was not imported from {tree}: protocore at {here}, pydantic model: {pydantic_model}")
    elif pydantic_model:
        sys.exit(f"the wheel's ToolGroup is a Pydantic model: protocore at {here}")


def main() -> None:
    check_origin()
    out: dict[str, Any] = {}
    for key, (module, name, valid, refused) in MODELS.items():
        ask_model(out, key, model_class(module, name), valid, refused)
        sequence_inputs(out, key, model_class(module, name))
    calls_matrix(out)
    recovery_matrix(out)
    middleware_matrix(out)
    observability_matrix(out)
    run_state_matrix(out)
    print(json.dumps(out, sort_keys=True, default=repr))


if __name__ == "__main__":
    main()
