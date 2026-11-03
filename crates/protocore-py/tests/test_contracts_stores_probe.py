# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions ``test_contracts_stores_parity.py`` asks of the store contracts.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Every answer is
reduced to plain data and an exception is recorded as its type, so the two
sides compare as data. Collected by pytest it asks nothing (no test
functions); its name only places it among the area's tests.

The matrix covers every model, dataclass, function and constant that
``protocore.contracts.{memory,workspace,background,search,skills}`` build
natively: every ``model_dump`` / ``model_dump_json`` keyword, shallow and deep
``model_copy``, ``copy``, ``==``, ``hash``, ``pickle`` of every protocol,
``model_validate`` and ``model_validate_json``, the errors a bad input raises,
and the declarations ``dataclasses`` reads.
"""
from __future__ import annotations

import copy
import dataclasses
import datetime
import json
import math
import pickle
import sys
import warnings
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

import pydantic  # noqa: E402

from protocore.contracts import background as bg  # noqa: E402
from protocore.contracts import memory as mem  # noqa: E402
from protocore.contracts import search as srch  # noqa: E402
from protocore.contracts import skills as skl  # noqa: E402
from protocore.contracts import workspace as ws  # noqa: E402

T0 = "2026-01-02T03:04:05Z"
T1 = "2026-02-03T04:05:06+00:00"
UTC = datetime.timezone.utc

#: The models, by case name: class, valid inputs (the first is the one the
#: dump matrix is asked of), inputs that must be refused, include/exclude
#: selections that exist on the model.
RECORD = {"id": "r1", "tenant_id": "t1", "scope": "project", "scope_key": "p1", "text": "the sky is blue",
          "created_at": T0, "updated_at": T1}
RECORD_FULL = {**RECORD, "kind": "decision", "metadata": {"k": [1, {"z": None}], "s": "x"},
               "source_refs": ["a", "b"], "provenance": {"source_kind": "agent", "run_id": "run", "observed_at": T0},
               "salience": 0.5, "embedding": [0.25, 1.0], "version": 3, "last_accessed_at": T1, "access_count": 4}
UNIT = {"id": "u1", "tenant_id": "t1", "scope": "session", "scope_key": "s1", "path": "a/b.txt", "size_bytes": 3,
        "sha256": "ab", "created_at": T0, "updated_at": T1}
UNIT_FULL = {**UNIT, "lifecycle": "durable", "content_type": "application/octet-stream", "searchable_text": "t",
             "summary": "s", "metadata": {"k": 1}, "source_refs": ["r"], "embedding": [1.0], "content": b"abc",
             "version": 2, "last_accessed_at": T1, "access_count": 1}
MANIFEST = {"id": "k1", "name": "n", "description": "d"}

MODELS: dict[str, dict[str, Any]] = {
    "scope_ref": dict(
        cls=mem.ScopeRef,
        valid=[{"scope": "user", "scope_key": "u1"}, {"scope": "global"}, {"scope": mem.MemoryScope.agent}],
        invalid=[{}, {"scope": "nope"}, {"scope": "user", "scope_key": 5}, {"scope": None}, {"scope_key": "x"}],
        select=[("inc", {"include": {"scope"}}), ("exc", {"exclude": {"scope_key"}})]),
    "provenance": dict(
        cls=mem.MemoryProvenance,
        valid=[{"source_kind": "agent", "run_id": "r", "observed_at": T0}, {}, {"source_kind": "x" * 64}],
        invalid=[{"source_kind": "x" * 65}, {"source_kind": 3}, {"observed_at": "not a time"}, {"run_id": 1}],
        select=[("inc", {"include": {"source_kind", "run_id"}}), ("exc", {"exclude": {"observed_at"}})]),
    "record": dict(
        cls=mem.MemoryRecord,
        valid=[RECORD_FULL, RECORD, {**RECORD, "scope": mem.MemoryScope.global_, "scope_key": ""}],
        invalid=[{}, {**RECORD, "salience": 1.5}, {**RECORD, "salience": -0.1}, {**RECORD, "version": 0},
                 {**RECORD, "access_count": -1}, {**RECORD, "scope": "nope"}, {**RECORD, "created_at": "x"},
                 {**RECORD, "metadata": []}, {**RECORD, "source_refs": "ab"}, {**RECORD, "embedding": ["a"]},
                 {**RECORD, "provenance": {"source_kind": 5}}, {"id": 1, "tenant_id": 2}],
        select=[("inc", {"include": {"id", "text", "metadata"}}), ("exc", {"exclude": {"embedding", "provenance"}}),
                ("exc_nested", {"exclude": {"provenance": {"run_id"}}}), ("inc_meta", {"include": {"metadata": {"k"}}})]),
    "write_result": dict(
        cls=mem.MemoryWriteResult,
        valid=[{"record": RECORD_FULL, "decision": "created", "similarity": 0.75}, {"record": RECORD, "decision": "merged"}],
        invalid=[{}, {"record": RECORD, "decision": "x"}, {"record": RECORD, "decision": "skipped", "similarity": 2},
                 {"record": {"id": "r"}, "decision": "created"}],
        select=[("inc", {"include": {"decision"}}), ("exc", {"exclude": {"record": {"text"}}})]),
    "hit": dict(
        cls=mem.MemoryHit,
        valid=[{"record": RECORD_FULL, "score": 1.5}, {"record": RECORD, "score": 0}],
        invalid=[{}, {"record": RECORD}, {"record": RECORD, "score": "x"}, {"score": 1.0}],
        select=[("inc", {"include": {"score"}}), ("exc", {"exclude": {"record": True}})]),
    "write_request": dict(
        cls=mem.MemoryWriteRequest,
        valid=[{"tenant_id": "t", "scope": "user", "scope_key": "u", "text": "x", "kind": "fact", "kind_given": True,
                "extra": {"a": None, "b": [1]}, "provenance": {"source_kind": "agent"}},
               {"tenant_id": "t", "scope": "global", "scope_key": "", "text": "x", "kind": "fact", "kind_given": False}],
        invalid=[{}, {"tenant_id": "t"}, {"tenant_id": "t", "scope": "x", "scope_key": "", "text": "", "kind": "",
                                            "kind_given": True}, {"tenant_id": "t", "scope": "user", "scope_key": "",
                                                                  "text": "", "kind": "", "kind_given": "maybe"}],
        select=[("inc", {"include": {"text", "kind_given"}}), ("exc", {"exclude": {"extra"}})]),
    "verdict": dict(
        cls=mem.MemoryWriteVerdict,
        valid=[{"refused": True, "message": "no", "result_metadata": {"a": 1}},
               {"kind": "fact", "metadata": {"m": [1]}, "source_refs": ["s"], "salience": 0.5}, {}],
        invalid=[{"refused": True}, {"refused": True, "message": "   "}, {"salience": 2.0}, {"salience": -1},
                 {"refused": "maybe"}, {"source_refs": [1]}, {"metadata": 3}],
        select=[("inc", {"include": {"refused", "message"}}), ("exc", {"exclude": {"metadata", "result_metadata"}})]),
    "scope_ref_ws": dict(
        cls=ws.WorkspaceScopeRef,
        valid=[{"scope": "task", "scope_key": "t1"}, {"scope": ws.WorkspaceScope.knowledge_base, "scope_key": "k"}],
        invalid=[{}, {"scope": "task"}, {"scope": "task", "scope_key": ""}, {"scope": "global", "scope_key": "a"}],
        select=[("inc", {"include": {"scope_key"}})]),
    "unit": dict(
        cls=ws.WorkspaceUnit,
        valid=[UNIT_FULL, UNIT, {**UNIT, "content": "plain text"}, {**UNIT, "content": "base64:YWJj"},
               {**UNIT, "content": b"\xff\xfe"}],
        invalid=[{}, {**UNIT, "content": "base64:!!!"}, {**UNIT, "content": 5}, {**UNIT, "size_bytes": -1},
                 {**UNIT, "scope_key": ""}, {**UNIT, "version": 0}, {**UNIT, "lifecycle": "x"},
                 {**UNIT, "access_count": -2}, {**UNIT, "embedding": "a"}],
        select=[("inc", {"include": {"path", "content"}}), ("exc", {"exclude": {"metadata", "embedding"}}),
                ("exc_content", {"exclude": {"content"}})]),
    "outcome": dict(
        cls=ws.WorkspaceWriteOutcome,
        valid=[{"unit": UNIT_FULL, "decision": "replaced", "evicted_paths": ["x", "y"]}, {"unit": UNIT, "decision": "created"}],
        invalid=[{}, {"unit": UNIT}, {"unit": UNIT, "decision": "gone"}, {"unit": UNIT, "decision": "created", "evicted_paths": [1]}],
        select=[("inc", {"include": {"decision", "evicted_paths"}}), ("exc", {"exclude": {"unit": {"content"}}})]),
    "ws_hit": dict(
        cls=ws.WorkspaceHit,
        valid=[{"unit": UNIT_FULL, "score": 2.5}, {"unit": UNIT, "score": 0}],
        invalid=[{}, {"unit": UNIT}, {"score": 1}, {"unit": 1, "score": 1}],
        select=[("inc", {"include": {"score"}}), ("exc", {"exclude": {"unit": True}})]),
    "index_doc": dict(
        cls=srch.IndexDoc,
        valid=[{"doc_id": "d", "tenant_id": "t", "fields": {"a": [1, 2], "b": {"c": None}}, "embeddings": [0.5]},
               {"doc_id": "d", "tenant_id": "t"}],
        invalid=[{}, {"doc_id": "d"}, {"doc_id": "d", "tenant_id": "t", "fields": []},
                 {"doc_id": "d", "tenant_id": "t", "embeddings": ["x"]}],
        select=[("inc", {"include": {"doc_id": True, "fields": {"a"}}}), ("exc", {"exclude": {"embeddings"}})]),
    "search_hit": dict(
        cls=srch.Hit,
        valid=[{"doc_id": "d", "score": 0.5, "fields": {"a": 1}}, {"doc_id": "d", "score": 3}],
        invalid=[{}, {"doc_id": "d"}, {"doc_id": "d", "score": "high"}, {"doc_id": "d", "score": 1, "fields": 1}],
        select=[("inc", {"include": {"score"}}), ("exc", {"exclude": {"fields"}})]),
    "skill_entry": dict(
        cls=skl.SkillIndexEntry,
        valid=[{"id": "i", "name": "n", "description": "d"}, {"id": "i", "name": "n", "description": "d", "enabled": False}],
        invalid=[{}, {"id": "i"}, {"id": "i", "name": "n", "description": "d", "enabled": "x"}, {"id": 1, "name": 2, "description": 3}],
        select=[("inc", {"include": {"name"}}), ("exc", {"exclude": {"enabled"}})]),
    "skill_bundle": dict(
        cls=skl.SkillBundle,
        valid=[{"manifest": MANIFEST, "body": "b"}, {"manifest": {**MANIFEST, "tenant_id": "t", "bundle_ref": "r"}, "body": ""}],
        invalid=[{}, {"manifest": MANIFEST}, {"body": "b"}, {"manifest": {"id": "k"}, "body": "b"}],
        select=[("inc", {"include": {"body"}}), ("exc", {"exclude": {"manifest": {"bundle_ref"}}})]),
    "skill_upsert": dict(
        cls=skl.SkillUpsertInput,
        valid=[{"name": "n", "description": "d", "body_md": "# b"}, {"name": "n", "description": "d", "body_md": "", "enabled": False}],
        invalid=[{}, {"name": "n"}, {"name": "n", "description": "d", "body_md": 4}],
        select=[("inc", {"include": {"name", "enabled"}}), ("exc", {"exclude": {"body_md"}})]),
    "skill_file": dict(
        cls=skl.SkillFileRef,
        valid=[{"path": "SKILL.md", "size_bytes": 10, "mime_type": "text/markdown", "content_hash": "ab"}],
        invalid=[{}, {"path": "p", "size_bytes": -1, "mime_type": "m", "content_hash": "h"},
                 {"path": "p", "size_bytes": "x", "mime_type": "m", "content_hash": "h"}, {"path": 1}],
        select=[("inc", {"include": {"path"}}), ("exc", {"exclude": {"content_hash"}})]),
}

DUMP_KEYWORDS: list[tuple[str, dict[str, Any]]] = [
    ("plain", {}),
    ("json_mode", {"mode": "json"}),
    ("exclude_unset", {"exclude_unset": True}),
    ("exclude_defaults", {"exclude_defaults": True}),
    ("exclude_none", {"exclude_none": True}),
    ("all_three", {"exclude_unset": True, "exclude_defaults": True, "exclude_none": True}),
    ("round_trip", {"round_trip": True}),
    ("by_alias", {"by_alias": True}),
]


def plain(value: Any) -> Any:
    """What a value is, as data both sides can compare."""
    if isinstance(value, datetime.datetime):
        return ["datetime", value.isoformat()]
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [type(value).__name__, [plain(v) for v in value]]
    if isinstance(value, (set, frozenset)):
        return [type(value).__name__, sorted(plain(v) for v in value)]
    if isinstance(value, float) and (math.isnan(value) or math.isinf(value)):
        return ["float", repr(value)]
    if value is None or isinstance(value, (bool, int, float, str)):
        if isinstance(value, str) and type(value) is not str:
            return [type(value).__name__, str(value)]
        return value
    if isinstance(value, bytes):
        return ["bytes", value.hex()]
    if hasattr(value, "model_dump") and hasattr(value, "model_fields"):
        return [type(value).__name__, plain(value.model_dump())]
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return [type(value).__name__, plain(dataclasses.asdict(value))]
    return [type(value).__name__, repr(value)]


def call(fn) -> Any:
    try:
        return plain(fn())
    except Exception as exc:  # noqa: BLE001 - the type is the answer
        return ["raised", type(exc).__name__]


def refusal(fn) -> Any:
    """What a refused input raises: type, title, and every line Pydantic lists."""
    try:
        fn()
    except pydantic.ValidationError as exc:
        lines = [[line["type"], list(line["loc"]), line["msg"]] for line in exc.errors(include_url=False, include_context=False, include_input=False)]
        return {"raised": "ValidationError", "title": exc.title, "count": exc.error_count(), "lines": plain(lines),
                "text": str(exc).replace("For further information visit https://errors.pydantic.dev/", "").splitlines()[0]}
    except Exception as exc:  # noqa: BLE001
        return {"raised": type(exc).__name__, "text": str(exc)}
    return {"raised": None}


def hashed(a, b) -> Any:
    try:
        return ["hashable", hash(a) == hash(b), isinstance(hash(a), int)]
    except TypeError as exc:
        return ["raised", "TypeError", str(exc).split(":")[0]]


def model_cases(out: dict[str, Any], key: str, spec: dict[str, Any]) -> None:
    cls = spec["cls"]
    first, *rest = spec["valid"]
    base = cls(**first)
    same = cls(**first)
    out[f"{key}.class"] = [cls.__name__, cls.__module__, cls.__qualname__]
    out[f"{key}.fields"] = list(cls.model_fields)
    out[f"{key}.schema"] = call(lambda: json.loads(json.dumps(cls.model_json_schema(), default=repr)))
    # --- construction and validation
    for i, given in enumerate(spec["valid"]):
        out[f"{key}.valid{i}.kwargs"] = call(lambda g=given: cls(**g).model_dump())
        out[f"{key}.valid{i}.validate"] = call(lambda g=given: cls.model_validate(g).model_dump())
        out[f"{key}.valid{i}.json"] = call(lambda g=given: cls(**g).model_dump_json())
        out[f"{key}.valid{i}.fields_set"] = call(lambda g=given: sorted(cls(**g).model_fields_set))
        out[f"{key}.valid{i}.validate_json_roundtrip"] = call(
            lambda g=given: cls.model_validate_json(cls(**g).model_dump_json()).model_dump())
        out[f"{key}.valid{i}.validate_json_eq"] = call(
            lambda g=given: cls.model_validate_json(cls(**g).model_dump_json()) == cls(**g))
        out[f"{key}.valid{i}.json_text_input"] = call(
            lambda g=given: cls.model_validate_json(json.dumps({k: v for k, v in g.items() if not isinstance(v, (bytes, mem.MemoryScope, ws.WorkspaceScope))}, default=str)).model_dump())
    for i, given in enumerate(spec["invalid"]):
        out[f"{key}.invalid{i}.kwargs"] = refusal(lambda g=given: cls(**g))
        out[f"{key}.invalid{i}.validate"] = refusal(lambda g=given: cls.model_validate(g))
        out[f"{key}.invalid{i}.json"] = refusal(lambda g=given: cls.model_validate_json(json.dumps(g, default=str)))
    out[f"{key}.invalid.not_json"] = refusal(lambda: cls.model_validate_json("{"))
    out[f"{key}.invalid.not_json_text"] = refusal(lambda: cls.model_validate_json("nope"))
    out[f"{key}.invalid.empty_json"] = refusal(lambda: cls.model_validate_json(""))
    out[f"{key}.invalid.json_list"] = refusal(lambda: cls.model_validate_json("[1]"))
    out[f"{key}.invalid.json_null"] = refusal(lambda: cls.model_validate_json("null"))
    out[f"{key}.invalid.not_mapping"] = refusal(lambda: cls.model_validate(3))
    out[f"{key}.invalid.positional"] = call(lambda: cls(1))
    # --- dumps
    cases = DUMP_KEYWORDS + spec["select"] + [
        (f"{n}+unset", {**kw, "exclude_unset": True}) for n, kw in spec["select"]] + [
        (f"{n}+json", {**kw, "mode": "json"}) for n, kw in spec["select"]]
    for given_at, instance in ((0, base),) + ((1, cls(**rest[0])) if rest else (1, base),):
        for name, kw in cases:
            out[f"{key}.i{given_at}.dump.{name}"] = call(lambda m=instance, kw=kw: m.model_dump(**kw))
            json_kw = {k: v for k, v in kw.items() if k != "mode"}
            out[f"{key}.i{given_at}.json.{name}"] = call(lambda m=instance, kw=json_kw: json.loads(m.model_dump_json(**kw)))
    out[f"{key}.dump.indent"] = call(lambda: base.model_dump_json(indent=2))
    out[f"{key}.dump.bad_keyword"] = call(lambda: base.model_dump(nonsense=1))
    out[f"{key}.dump.bad_mode"] = call(lambda: base.model_dump(mode="yaml"))
    # --- copies
    shallow = base.model_copy()
    deep = base.model_copy(deep=True)
    out[f"{key}.copy.equal"] = call(lambda: [shallow == base, deep == base, type(shallow).__name__, shallow is not base])
    out[f"{key}.copy.copy"] = call(lambda: [copy.copy(base) == base, copy.deepcopy(base) == base])
    name = next(iter(cls.model_fields))
    out[f"{key}.copy.update"] = call(lambda: base.model_copy(update={name: "UPDATED"}).model_dump())
    out[f"{key}.copy.update_fields_set"] = call(lambda: sorted(base.model_copy(update={name: "U"}).model_fields_set))
    out[f"{key}.copy.update_unknown"] = call(lambda: base.model_copy(update={"zz": 1}).model_dump())
    out[f"{key}.copy.deep_update"] = call(lambda: base.model_copy(update={name: "U"}, deep=True).model_dump())
    # --- equality and hashing
    other = cls(**rest[0]) if rest else base
    out[f"{key}.eq"] = call(lambda: [base == same, base != same, base == other, base != other, base == 1, base == None])  # noqa: E711
    out[f"{key}.hash"] = hashed(base, same)
    out[f"{key}.hash_other"] = call(lambda: hash(base) == hash(other) if base != other else "same")
    out[f"{key}.set"] = call(lambda: len({base, same}))
    # --- pickle
    for proto in range(pickle.HIGHEST_PROTOCOL + 1):
        out[f"{key}.pickle{proto}"] = call(lambda p=proto: (lambda back: [back == base, type(back).__name__, back.model_dump()])(
            pickle.loads(pickle.dumps(base, p))))
    # --- iteration and the rest of the surface
    out[f"{key}.iter"] = call(lambda: list(dict(base)))
    out[f"{key}.repr"] = call(lambda: repr(base))
    out[f"{key}.str"] = call(lambda: str(base))
    out[f"{key}.extra"] = call(lambda: base.model_extra)
    out[f"{key}.fields_set"] = call(lambda: sorted(base.model_fields_set))
    out[f"{key}.construct"] = call(lambda: cls.model_construct(**first).model_dump())
    out[f"{key}.construct_set"] = call(lambda: sorted(cls.model_construct(**first).model_fields_set))
    # --- frozen
    out[f"{key}.assign"] = refusal(lambda: setattr(base, name, "x"))
    out[f"{key}.assign_unknown"] = call(lambda: setattr(base, "zz_not_a_field", 1))
    out[f"{key}.delete"] = call(lambda: delattr(base, name))
    # --- the values the fields hold
    out[f"{key}.read"] = call(lambda: {f: getattr(base, f) for f in cls.model_fields})
    out[f"{key}.read_types"] = call(lambda: {f: type(getattr(base, f)).__name__ for f in cls.model_fields})
    out[f"{key}.read_twice_same"] = call(lambda: {f: getattr(base, f) is getattr(base, f) for f in cls.model_fields})


def memory_cases(out: dict[str, Any]) -> None:
    out["memory.ScopeRef.as_tuple"] = call(lambda: [mem.ScopeRef(scope=s, scope_key="k").as_tuple() for s in mem.MemoryScope])
    out["memory.ScopeRef.as_tuple.global"] = call(lambda: mem.ScopeRef(scope="global").as_tuple())
    out["memory.ScopeRef.as_tuple.type"] = call(lambda: type(mem.ScopeRef(scope="global").as_tuple()).__name__)
    out["memory.DEFAULT_RECALL_SCOPES"] = call(lambda: mem.DEFAULT_RECALL_SCOPES)
    out["memory.DEFAULT_RECALL_SCOPES.members"] = call(lambda: [s is mem.MemoryScope(s.value) for s in mem.DEFAULT_RECALL_SCOPES])
    out["memory.MEMORY_SOURCE_KINDS"] = call(lambda: mem.MEMORY_SOURCE_KINDS)
    out["memory.MEMORY_KINDS"] = call(lambda: mem.MEMORY_KINDS)
    out["memory.MEMORY_BLOCKED_PLACEHOLDER"] = call(lambda: mem.MEMORY_BLOCKED_PLACEHOLDER)
    for name, args, kw in [
        ("plain", ("x",), {}), ("reason", ("x",), {"reason": "injection"}), ("empty_reason", ("x",), {"reason": ""}),
        ("none_reason", ("x",), {"reason": None}), ("not_text", (5,), {"reason": 3}), ("positional_reason", ("x", "r"), {}),
        ("no_args", (), {}), ("falsy_reason", ("x",), {"reason": 0}), ("unicode", ("x",), {"reason": "запрет"}),
    ]:
        out[f"memory.blocked_memory_placeholder.{name}"] = call(lambda a=args, k=kw: mem.blocked_memory_placeholder(*a, **k))
    # the verdict's constructors
    for name, fn in [
        ("allow_none", lambda: mem.MemoryWriteVerdict.allow()),
        ("allow_all", lambda: mem.MemoryWriteVerdict.allow(kind="fact", metadata={"m": 1}, source_refs=("a", "b"), salience=0.3,
                                                          result_metadata={"r": 2})),
        ("allow_empty", lambda: mem.MemoryWriteVerdict.allow(metadata={}, source_refs=[], result_metadata=None)),
        ("allow_bad_salience", lambda: mem.MemoryWriteVerdict.allow(salience=3)),
        ("allow_positional", lambda: mem.MemoryWriteVerdict.allow("fact")),
        ("allow_pairs", lambda: mem.MemoryWriteVerdict.allow(metadata=[("a", 1)])),
        ("refuse", lambda: mem.MemoryWriteVerdict.refuse("because")),
        ("refuse_meta", lambda: mem.MemoryWriteVerdict.refuse("because", result_metadata={"x": 1})),
        ("refuse_blank", lambda: mem.MemoryWriteVerdict.refuse("  ")),
        ("refuse_nothing", lambda: mem.MemoryWriteVerdict.refuse()),
        ("refuse_keyword", lambda: mem.MemoryWriteVerdict.refuse(message="m")),
    ]:
        out[f"memory.MemoryWriteVerdict.{name}"] = call(lambda f=fn: f().model_dump())
        out[f"memory.MemoryWriteVerdict.{name}.fields_set"] = call(lambda f=fn: sorted(f().model_fields_set))
        out[f"memory.MemoryWriteVerdict.{name}.refusal"] = refusal(fn)
    out["memory.MemoryWriteVerdict.subclass_allow"] = call(lambda: type(type("V", (mem.MemoryWriteVerdict,), {}).allow()).__name__)
    # a mirrored field reads back what was given
    meta = {"o": object, "b": b"x"}
    out["memory.record.metadata_identity"] = call(lambda: mem.MemoryRecord(**{**RECORD, "metadata": meta}).metadata == meta)
    out["memory.record.metadata_dump_json"] = call(lambda: json.loads(mem.MemoryRecord(**{**RECORD, "metadata": {"b": b"x"}}).model_dump_json())["metadata"])


def workspace_cases(out: dict[str, Any]) -> None:
    out["workspace.DEFAULT_WORKSPACE_LIFECYCLE"] = call(lambda: [ws.DEFAULT_WORKSPACE_LIFECYCLE, ws.DEFAULT_WORKSPACE_LIFECYCLE is ws.WorkspaceLifecycle.scratch])
    out["workspace.prefix"] = call(lambda: ws._WORKSPACE_CONTENT_B64_PREFIX)
    out["workspace.ScopeRef.as_tuple"] = call(lambda: [ws.WorkspaceScopeRef(scope=s, scope_key="k").as_tuple() for s in ws.WorkspaceScope])
    unit = ws.WorkspaceUnit(**UNIT_FULL)
    out["workspace.unit.content_python"] = call(lambda: unit.model_dump()["content"])
    out["workspace.unit.content_json"] = call(lambda: unit.model_dump(mode="json")["content"])
    out["workspace.unit.content_json_text"] = call(lambda: json.loads(unit.model_dump_json())["content"])
    out["workspace.unit.content_binary"] = call(lambda: json.loads(ws.WorkspaceUnit(**{**UNIT, "content": b"\xff\x00"}).model_dump_json())["content"])
    out["workspace.unit.content_str_read"] = call(lambda: ws.WorkspaceUnit(**{**UNIT, "content": "héllo"}).content)
    out["workspace.unit.content_b64_read"] = call(lambda: ws.WorkspaceUnit(**{**UNIT, "content": "base64:/w=="}).content)
    out["workspace.unit.content_none"] = call(lambda: ws.WorkspaceUnit(**UNIT).content)
    out["workspace.unit.content_bytearray"] = call(lambda: ws.WorkspaceUnit(**{**UNIT, "content": bytearray(b"ab")}).content)
    out["workspace.unit.content_malformed"] = refusal(lambda: ws.WorkspaceUnit(**{**UNIT, "content": "base64:%%%"}))
    out["workspace.unit.content_roundtrip_json"] = call(lambda: ws.WorkspaceUnit.model_validate_json(
        ws.WorkspaceUnit(**{**UNIT, "content": b"\x00\xff\x10"}).model_dump_json()).content)
    out["workspace.unit.content_roundtrip_dump"] = call(lambda: ws.WorkspaceUnit.model_validate(
        ws.WorkspaceUnit(**{**UNIT, "content": b"\x00\xff\x10"}).model_dump(mode="json")).content)
    out["workspace.unit.content_exclude_unset"] = call(lambda: ws.WorkspaceUnit(**{**UNIT, "content": b"a"}).model_dump(exclude_unset=True).get("content"))
    out["workspace.unit.content_eq"] = call(lambda: ws.WorkspaceUnit(**{**UNIT, "content": b"a"}) == ws.WorkspaceUnit(**{**UNIT, "content": "a"}))
    out["workspace.unit.hash"] = hashed(unit, ws.WorkspaceUnit(**UNIT_FULL))
    # an update is not validated, and a body given as bytes stays bytes
    plain_unit = ws.WorkspaceUnit(**UNIT)
    for name, update in [
        ("bytes", {"content": b"zz"}), ("bytearray", {"content": bytearray(b"zz")}), ("prefixed", {"content": "base64:YWJj"}),
        ("text", {"content": "text"}), ("none", {"content": None}), ("binary", {"content": b"\xff\x00"}),
        ("with_fields", {"content": b"zz", "version": 3, "path": "q"}), ("unvalidated", {"size_bytes": -5, "scope_key": ""}),
        ("other_only", {"path": "q"}),
    ]:
        for label, source in (("body", unit), ("bare", plain_unit)):
            out[f"workspace.unit.copy.{name}.{label}.dump"] = call(lambda s=source, u=update: s.model_copy(update=u).model_dump())
            out[f"workspace.unit.copy.{name}.{label}.json"] = call(lambda s=source, u=update: s.model_copy(update=u).model_dump_json())
            out[f"workspace.unit.copy.{name}.{label}.content"] = call(lambda s=source, u=update: s.model_copy(update=u).content)
            out[f"workspace.unit.copy.{name}.{label}.set"] = call(lambda s=source, u=update: sorted(s.model_copy(update=u).model_fields_set))
            out[f"workspace.unit.copy.{name}.{label}.eq"] = call(lambda s=source, u=update: [s.model_copy(update=u) == s, s.model_copy(update=u) == s.model_copy(update=u)])
        out[f"workspace.unit.copy.{name}.then_copy"] = call(lambda u=update: plain_unit.model_copy(update=u).model_copy(update={"access_count": 7}).model_dump())
        out[f"workspace.unit.copy.{name}.pickle"] = call(lambda u=update: pickle.loads(pickle.dumps(plain_unit.model_copy(update=u))) == plain_unit.model_copy(update=u))


def search_skills_cases(out: dict[str, Any]) -> None:
    out["search.fields_identity"] = call(lambda: srch.IndexDoc(doc_id="d", tenant_id="t", fields={"o": object}).fields)
    out["search.hit_fields_bytes"] = call(lambda: json.loads(srch.Hit(doc_id="d", score=1, fields={"b": b"x"}).model_dump_json())["fields"])
    out["skills.bundle.manifest_type"] = call(lambda: type(skl.SkillBundle(manifest=MANIFEST, body="b").manifest).__name__)
    out["skills.bundle.manifest_instance"] = call(lambda: skl.SkillBundle(manifest=skl.SkillManifest(**MANIFEST), body="b").manifest.id
                                                  if hasattr(skl, "SkillManifest") else "no SkillManifest")
    out["skills.constants"] = call(lambda: [skl.SKILL_ENTRY_PATH, skl.SKILL_ENTRY_MIME_TYPE])


def background_cases(out: dict[str, Any]) -> None:
    from protocore.contracts.background import BackgroundTaskView  # noqa: PLC0415

    out["background.view.record"] = call(lambda: isinstance(bg.TaskRecord("t", "s"), BackgroundTaskView))
    out["background.view.minted"] = call(lambda: isinstance(bg.TaskRecord.minted("t", bg.WorkSpec("s")), BackgroundTaskView))
    out["background.view.spec"] = call(lambda: isinstance(bg.WorkSpec("s"), BackgroundTaskView))
    out["background.view.class_has_fields"] = call(lambda: [hasattr(bg.TaskRecord, f.name) for f in dataclasses.fields(bg.TaskRecord)])
    out["background.BACKGROUND_TERMINAL_STATUSES"] = call(lambda: bg.BACKGROUND_TERMINAL_STATUSES)
    ref = bg.AgentRef("coder")
    spec = bg.WorkSpec(session_id="s", kind="agent", label="l", agent=ref, owner_scope="o", expected_seconds=1.5)
    rec = bg.TaskRecord(id="t", session_id="s", status="running", started_at=1.0)
    for key, cls, value in (("AgentRef", bg.AgentRef, ref), ("WorkSpec", bg.WorkSpec, spec), ("TaskRecord", bg.TaskRecord, rec)):
        base = f"background.{key}"
        out[f"{base}.class"] = [cls.__name__, cls.__module__, cls.__qualname__, dataclasses.is_dataclass(cls)]
        out[f"{base}.params"] = call(lambda c=cls: {k: getattr(c.__dataclass_params__, k) for k in
                                                    ("init", "repr", "eq", "order", "unsafe_hash", "frozen")})
        out[f"{base}.fields"] = call(lambda c=cls: [[f.name, f.init, f.repr, f.compare, f.kw_only,
                                                    None if f.default is dataclasses.MISSING else f.default,
                                                    f.default_factory is not dataclasses.MISSING]
                                                   for f in dataclasses.fields(c)])
        out[f"{base}.match_args"] = call(lambda c=cls: c.__match_args__)
        out[f"{base}.repr"] = call(lambda v=value: repr(v))
        out[f"{base}.eq"] = call(lambda v=value, c=cls: [v == copy.copy(v), v == c(*[getattr(v, f.name) for f in dataclasses.fields(c)]), v == 1, v != copy.copy(v)])
        out[f"{base}.hash"] = hashed(value, copy.copy(value))
        out[f"{base}.copy"] = call(lambda v=value: [copy.copy(v) == v, copy.deepcopy(v) == v, copy.copy(v) is not v])
        out[f"{base}.asdict"] = call(lambda v=value: dataclasses.asdict(v))
        out[f"{base}.astuple"] = call(lambda v=value: dataclasses.astuple(v))
        out[f"{base}.replace"] = call(lambda v=value, c=cls: dataclasses.replace(v, **{dataclasses.fields(c)[0].name: "NEW"}))
        out[f"{base}.pickle"] = call(lambda v=value: [[pickle.loads(pickle.dumps(v, p)) == v for p in range(pickle.HIGHEST_PROTOCOL + 1)]])
        out[f"{base}.no_args"] = call(lambda c=cls: c())
        out[f"{base}.unknown_kw"] = call(lambda c=cls: c(zz=1))
        out[f"{base}.too_many"] = call(lambda c=cls: c(*range(40)))
        out[f"{base}.too_many_text"] = call(lambda c=cls: str(c(*range(40)) if False else "n/a"))
        out[f"{base}.slots"] = call(lambda v=value: hasattr(v, "__dict__"))
        out[f"{base}.unknown_attr"] = call(lambda v=copy.copy(value): setattr(v, "zz", 1))
        out[f"{base}.unknown_read"] = call(lambda v=value: v.zz)
    for label, fn in [
        ("AgentRef.missing", lambda: bg.AgentRef()), ("AgentRef.default", lambda: bg.AgentRef("n").child_run_id),
        ("AgentRef.assign", lambda: setattr(ref, "name", "x")), ("AgentRef.delete", lambda: delattr(ref, "name")),
        ("AgentRef.assign_unknown", lambda: setattr(ref, "zz", 1)),
        ("AgentRef.kw", lambda: bg.AgentRef(name="n", child_run_id="c").child_run_id),
        ("AgentRef.dup", lambda: bg.AgentRef("n", name="m")),
        ("AgentRef.any_objects", lambda: bg.AgentRef(1, [2]).name),
        ("WorkSpec.missing", lambda: bg.WorkSpec()), ("WorkSpec.defaults", lambda: dataclasses.asdict(bg.WorkSpec("s"))),
        ("WorkSpec.assign", lambda: setattr(spec, "label", "x")), ("WorkSpec.hash_ok", lambda: hash(bg.WorkSpec("s")) == hash(bg.WorkSpec("s"))),
        ("WorkSpec.hash_agent", lambda: hash(bg.WorkSpec("s", agent=ref)) == hash(bg.WorkSpec("s", agent=bg.AgentRef("coder")))),
        ("WorkSpec.positional", lambda: dataclasses.astuple(bg.WorkSpec("s", "agent", "l", "tc", True, 1.0, 2.0, ref, "o"))),
        ("TaskRecord.missing", lambda: bg.TaskRecord()), ("TaskRecord.one", lambda: bg.TaskRecord("t")),
        ("TaskRecord.defaults", lambda: dataclasses.asdict(bg.TaskRecord("t", "s"))),
        ("TaskRecord.positional", lambda: dataclasses.astuple(bg.TaskRecord("t", "s", "agent", "o", "running", "l", 1.0, 2.0, 3, "e", 4.0, 5.0, True, "tc", ref))),
        ("TaskRecord.assign", lambda: [setattr(rec, "status", "failed"), rec.status, rec.terminal][1:]),
        ("TaskRecord.assign_any", lambda: [setattr(rec, "label", 5), rec.label][1:]),
        ("TaskRecord.assign_unknown", lambda: setattr(rec, "zz", 1)),
        ("TaskRecord.assign_property", lambda: setattr(rec, "terminal", True)),
        ("TaskRecord.delete", lambda: (delattr(rec, "label"), rec.label)),
        ("TaskRecord.delete_unknown", lambda: delattr(rec, "zz")),
        ("TaskRecord.hash", lambda: hash(rec)),
        ("TaskRecord.subclass_attr", lambda: (lambda r: [setattr(r, "extra", 1), r.extra, r.__dict__.get("extra"), delattr(r, "extra")][1:3])(
            type("SubRecord", (bg.TaskRecord,), {})("t", "s"))),
        ("TaskRecord.subclass_eq", lambda: type("SubRecord2", (bg.TaskRecord,), {})("t", "s") == bg.TaskRecord("t", "s")),
        ("TaskRecord.subclass_field", lambda: (lambda r: [setattr(r, "status", "failed"), r.terminal][1])(type("SubRecord3", (bg.TaskRecord,), {})("t", "s"))),
    ]:
        out[f"background.{label}"] = call(lambda f=fn: f())
        out[f"background.{label}.refusal"] = refusal(fn) if "Error" in label else None
    # terminal and duration
    for status in ("pending", "running", "succeeded", "failed", "timed_out", "stopped", "orphaned", "", "Succeeded"):
        out[f"background.terminal.{status}"] = call(lambda s=status: bg.TaskRecord("t", "s", status=s).terminal)
    out["background.terminal.nonstr"] = call(lambda: bg.TaskRecord("t", "s", status=3).terminal)
    out["background.terminal.unhashable"] = call(lambda: bg.TaskRecord("t", "s", status=[]).terminal)
    for name, started, finished in [
        ("none", None, None), ("started_only", 1.0, None), ("finished_only", None, 1.0), ("both", 1.0, 3.5), ("ints", 1, 4),
        ("zero", 2.0, 2.0), ("negative", 5.0, 1.0), ("negative_int", 5, 1), ("nan", float("nan"), 1.0),
        ("inf", 0.0, float("inf")), ("mixed", 1, 2.5), ("text", "a", "b"), ("neg_zero", 1.0, 1.0 - 0.0),
    ]:
        rec2 = bg.TaskRecord("t", "s", started_at=started, finished_at=finished)
        out[f"background.duration.{name}"] = call(lambda r=rec2: [r.duration_seconds, type(r.duration_seconds).__name__])
    # minted
    for name, make in [
        ("plain", lambda: bg.WorkSpec("s")),
        ("full", lambda: bg.WorkSpec("s", "agent", "l", "tc", True, 1.0, 2.0, ref, "o")),
    ]:
        out[f"background.minted.{name}"] = call(lambda m=make: dataclasses.asdict(bg.TaskRecord.minted("id1", m())))
        out[f"background.minted.{name}.agent_shared"] = call(lambda m=make: (lambda s: bg.TaskRecord.minted("i", s).agent is s.agent)(m()))
    out["background.minted.class"] = call(lambda: type(bg.TaskRecord.minted("i", bg.WorkSpec("s"))).__name__)
    out["background.minted.subclass"] = call(lambda: type(type("R", (bg.TaskRecord,), {}).minted("i", bg.WorkSpec("s"))).__name__)
    out["background.minted.not_a_spec"] = call(lambda: bg.TaskRecord.minted("i", object()))
    out["background.minted.duck"] = call(lambda: dataclasses.asdict(bg.TaskRecord.minted("i", type("D", (), dict(
        session_id="s", kind="agent", owner_scope="", label="", timeout_seconds=None, expected_seconds=None,
        notify_on_finish=False, tool_call_id="", agent=None))())))
    # describe_finished_task
    def described(**kw) -> str:
        return bg.describe_finished_task(bg.TaskRecord("t-1", "s", **kw))
    for name, kw in [
        ("bare", {}), ("label", {"label": "build"}), ("error", {"error": "boom", "exit_code": 2}), ("exit", {"exit_code": 3}),
        ("exit_zero", {"exit_code": 0}), ("agent", {"kind": "agent", "agent": bg.AgentRef("coder")}),
        ("agent_noname", {"kind": "agent", "agent": bg.AgentRef("")}), ("agent_none", {"kind": "agent"}),
        ("command_with_agent", {"kind": "command", "agent": bg.AgentRef("x")}),
        ("duration", {"started_at": 10.0, "finished_at": 12.25}), ("duration_round_even", {"started_at": 0.0, "finished_at": 0.25}),
        ("duration_round_up", {"started_at": 0.0, "finished_at": 0.35}), ("duration_neg", {"started_at": 5.0, "finished_at": 1.0}),
        ("duration_big", {"started_at": 0.0, "finished_at": 1e22}), ("duration_inf", {"started_at": 0.0, "finished_at": float("inf")}),
        ("duration_nan", {"started_at": float("nan"), "finished_at": 1.0}), ("duration_int", {"started_at": 1, "finished_at": 4}),
        ("everything", {"status": "failed", "label": "build", "kind": "agent", "agent": bg.AgentRef("c"), "error": "x",
                        "started_at": 1.0, "finished_at": 3.0}),
        ("unicode", {"label": "сборка", "error": "ошибка"}),
    ]:
        out[f"background.describe.{name}"] = call(lambda k=kw: described(**k))
    duck = type("Duck", (), dict(id="d", status="done", kind="command", label="", exit_code=None, error="",
                                 duration_seconds=None, agent=None))
    out["background.describe.duck"] = call(lambda: bg.describe_finished_task(duck()))
    out["background.describe.duck_missing"] = call(lambda: bg.describe_finished_task(object()))
    out["background.describe.none"] = call(lambda: bg.describe_finished_task(None))
    out["background.describe.nonstr_id"] = call(lambda: bg.describe_finished_task(type("D2", (duck,), dict(id=5))()))


def main() -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key, spec in MODELS.items():
        model_cases(out, key, spec)
    memory_cases(out)
    workspace_cases(out)
    search_skills_cases(out)
    background_cases(out)
    return out


if __name__ == "__main__":
    answers = main()
    print(json.dumps(answers, sort_keys=True, default=repr))
