# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions ``test_types_parity.py`` asks a model implementation.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Every answer is
reduced to plain data (``repr`` of what JSON cannot hold), and an exception is
recorded as its type name, so the two sides compare as data. Collected by pytest it asks nothing (no
test functions); its name only places it among the area's tests.

The subclasses below are the reference models: written against the pin they
are ordinary Pydantic subclasses, and the native side must answer as they do.
"""
from __future__ import annotations

import copy
import datetime
import json
import sys
import warnings
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

from protocore.contracts.llm import LLMRequest  # noqa: E402
from protocore.contracts.runtime_constants import LoopConstants  # noqa: E402
from protocore.contracts.types import (  # noqa: E402
    ContentBlockKind,
    Message,
    MessageRole,
    TextBlock,
    ToolCallRecord,
    ToolResultBlock,
    ToolUseBlock,
)

STAMP = "2026-01-02T03:04:05Z"


class NotedText(TextBlock):
    note: str = "n"


class TaggedRecord(ToolCallRecord):
    tags: list[str] = []
    weight: float | None = None


class PlainSub(TextBlock):
    pass


def plain(value: Any) -> Any:
    if isinstance(value, datetime.datetime):
        # The instant, not the class of its zone (Pydantic's ``TzInfo(0)``
        # and ``timezone.utc`` are the same zone).
        return ["datetime", value.isoformat()]
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [type(value).__name__, [plain(v) for v in value]]
    if isinstance(value, (set, frozenset)):
        return ["set", sorted(plain(v) for v in value)]
    if value is None or isinstance(value, (bool, int, float, str)):
        if isinstance(value, str) and type(value) is not str:
            return [type(value).__name__, str(value)]
        return value
    return [type(value).__name__, repr(value)]


def models() -> dict[str, Any]:
    text = TextBlock(text="a")
    use = ToolUseBlock(tool_call_id="c1", name="Read", arguments_json='{"p":1}')
    result = ToolResultBlock(tool_call_id="c1", content="out", metadata={"k": [1, 2]})
    message = Message(role=MessageRole.assistant, content_blocks=[text, use], created_at=STAMP, metadata={"a": {"b": 1}})
    validated = Message.model_validate({"role": "assistant", "content_blocks": [{"kind": "text", "text": "x"}],
                                        "created_at": STAMP})
    record = ToolCallRecord(tool_call_id="r", name="Read", arguments_json="{}", success=True, error=None)
    request = LLMRequest(model="m", messages=[message], temperature=0.5)
    rc = LoopConstants(max_turns_per_run=7)
    return {"text": text, "use": use, "result": result, "message": message, "validated": validated,
            "record": record, "request": request, "rc": rc}


DUMP_KEYWORDS: list[tuple[str, dict[str, Any]]] = [
    ("plain", {}),
    ("json_mode", {"mode": "json"}),
    ("exclude_unset", {"exclude_unset": True}),
    ("exclude_defaults", {"exclude_defaults": True}),
    ("exclude_none", {"exclude_none": True}),
    ("unset_defaults_none", {"exclude_unset": True, "exclude_defaults": True, "exclude_none": True}),
]

#: include/exclude per model: fields that exist on it.
SELECTORS: dict[str, list[tuple[str, dict[str, Any]]]] = {
    "text": [("include", {"include": {"text"}}), ("exclude", {"exclude": {"kind"}})],
    "use": [("include", {"include": {"name", "kind"}}), ("exclude", {"exclude": {"arguments_json"}})],
    "result": [("include", {"include": {"metadata": {"k"}}}), ("exclude", {"exclude": {"metadata": True}})],
    "message": [("include", {"include": {"role": True, "content_blocks": {0: {"text"}}}}),
                ("exclude", {"exclude": {"created_at": True, "content_blocks": {1}}}),
                ("exclude_all_blocks", {"exclude": {"content_blocks": {"__all__": {"kind"}}}})],
    "validated": [("include", {"include": {"role"}}), ("exclude", {"exclude": {"created_at", "metadata"}})],
    "record": [("include", {"include": {"name", "error"}}), ("exclude", {"exclude": {"arguments_json"}})],
    "request": [("include", {"include": {"model", "temperature"}}),
                ("exclude", {"exclude": {"messages": {0: {"created_at"}}}})],
    "rc": [("include", {"include": {"max_turns_per_run", "model_context_window"}}),
           ("exclude_some", {"exclude": {"model_context_window"}})],
}


def call(fn) -> Any:
    try:
        return plain(fn())
    except Exception as exc:  # noqa: BLE001 - the type is the answer
        return ["raised", type(exc).__name__]


def dump_matrix(out: dict[str, Any]) -> None:
    for name, model in models().items():
        cases = DUMP_KEYWORDS + SELECTORS.get(name, []) + [
            (f"{key}+unset", {**kw, "exclude_unset": True}) for key, kw in SELECTORS.get(name, [])]
        for key, kw in cases:
            if name == "rc" and key == "plain":
                out[f"{name}.dump.{key}"] = call(lambda m=model: len(m.model_dump()))
                continue
            out[f"{name}.dump.{key}"] = call(lambda m=model, kw=kw: m.model_dump(**kw))
            json_kw = {k: v for k, v in kw.items() if k != "mode"}
            out[f"{name}.json.{key}"] = call(lambda m=model, kw=json_kw: json.loads(m.model_dump_json(**kw)))


def copy_matrix(out: dict[str, Any]) -> None:
    for name, model in models().items():
        shallow = model.model_copy()
        deep = model.model_copy(deep=True)
        out[f"{name}.copy.equal"] = call(lambda: (shallow == model, deep == model))
        out[f"{name}.copy.type"] = call(lambda: (type(shallow).__name__, type(deep).__name__))
        for field in ("metadata", "content_blocks", "messages"):
            if field in type(model).model_fields:
                out[f"{name}.copy.{field}.shared"] = call(
                    lambda f=field: (getattr(shallow, f) is getattr(model, f), getattr(deep, f) is getattr(model, f)))
        out[f"{name}.copy.fields_set"] = call(lambda: (sorted(shallow.model_fields_set), sorted(deep.model_fields_set)))
        out[f"{name}.copy.dump_unset"] = call(lambda: shallow.model_dump(exclude_unset=True)
                                              if name != "rc" else sorted(shallow.model_dump(exclude_unset=True)))
    message = models()["message"]
    shallow = message.model_copy()
    shallow.metadata["added"] = 1
    out["message.copy.shallow_shares_metadata_write"] = call(lambda: "added" in message.metadata)
    message = models()["message"]
    deep = message.model_copy(deep=True)
    deep.metadata["added"] = 1
    out["message.copy.deep_isolates_metadata_write"] = call(lambda: "added" in message.metadata)
    message = models()["message"]
    out["message.copy.update"] = call(lambda: message.model_copy(update={"reasoning_content": "r"}).model_dump(
        exclude_unset=True))
    out["message.copy.update.fields_set"] = call(lambda: sorted(
        message.model_copy(update={"reasoning_content": "r"}).model_fields_set))


def hash_matrix(out: dict[str, Any]) -> None:
    built = models()
    for name, model in built.items():
        out[f"{name}.hash"] = call(lambda m=model: hash(m) == hash(m.model_copy()))
    out["message.hash.no_metadata"] = call(lambda: hash(Message(role="user", content_blocks=[TextBlock(text="x")],
                                                                created_at=STAMP)) is not None)
    out["text.hash.equal_values"] = call(lambda: hash(TextBlock(text="a")) == hash(TextBlock(text="a")))


def construct_matrix(out: dict[str, Any]) -> None:
    for name, kind, data in [
        ("text", TextBlock, {"text": "c"}),
        ("record", ToolCallRecord, {"tool_call_id": "x", "name": "n", "arguments_json": "{}", "success": False}),
        ("message", Message, {"role": MessageRole.user, "content_blocks": (TextBlock(text="q"),),
                              "created_at": datetime.datetime(2026, 1, 2, 3, 4, 5, tzinfo=datetime.timezone.utc)}),
    ]:
        out[f"{name}.construct.dump"] = call(lambda k=kind, d=data: k.model_construct(**d).model_dump())
        out[f"{name}.construct.type"] = call(lambda k=kind, d=data: type(k.model_construct(**d)).__name__)
        out[f"{name}.construct.fields_set"] = call(lambda k=kind, d=data: sorted(k.model_construct(**d).model_fields_set))
        out[f"{name}.construct.explicit_set"] = call(
            lambda k=kind, d=data: sorted(k.model_construct(_fields_set={"text"} if "text" in d else set(), **d)
                                          .model_fields_set))
        out[f"{name}.construct.equal"] = call(lambda k=kind, d=data: k.model_construct(**d) == k(**d))


def subclass_matrix(out: dict[str, Any]) -> None:
    s = NotedText(text="a", note="z")
    out["sub.dump"] = call(lambda: s.model_dump())
    out["sub.json"] = call(lambda: s.model_dump_json())
    out["sub.dump.exclude_defaults"] = call(lambda: NotedText(text="a").model_dump(exclude_defaults=True))
    out["sub.dump.exclude_unset"] = call(lambda: NotedText(text="a").model_dump(exclude_unset=True))
    out["sub.eq_base"] = call(lambda: (s == TextBlock(text="a"), TextBlock(text="a") == s))
    out["sub.eq_plain_sub_base"] = call(lambda: (PlainSub(text="a") == TextBlock(text="a"),
                                                 TextBlock(text="a") == PlainSub(text="a")))
    out["sub.eq_self"] = call(lambda: s == NotedText(text="a", note="z"))
    out["sub.eq_diff_note"] = call(lambda: s == NotedText(text="a", note="y"))
    out["sub.hash"] = call(lambda: hash(s) == hash(NotedText(text="a", note="z")))
    out["sub.hash_plain"] = call(lambda: hash(PlainSub(text="a")) == hash(PlainSub(text="a")))
    out["sub.in_set"] = call(lambda: len({s, NotedText(text="a", note="z"), NotedText(text="a", note="y")}))
    out["sub.copy"] = call(lambda: (type(copy.copy(s)).__name__, copy.copy(s).note, copy.copy(s) == s))
    out["sub.deepcopy"] = call(lambda: (type(copy.deepcopy(s)).__name__, copy.deepcopy(s).note,
                                        copy.deepcopy(s) == s))
    out["sub.deepcopy_plain"] = call(lambda: type(copy.deepcopy(PlainSub(text="a"))).__name__)
    out["sub.model_copy"] = call(lambda: (type(s.model_copy(update={"note": "q"})).__name__,
                                          s.model_copy(update={"note": "q"}).note,
                                          sorted(s.model_copy(update={"note": "q"}).model_fields_set)))
    out["sub.model_copy_deep"] = call(lambda: (type(s.model_copy(deep=True)).__name__, s.model_copy(deep=True).note))
    out["sub.validate"] = call(lambda: (type(NotedText.model_validate({"text": "t", "note": "v"})).__name__,
                                        NotedText.model_validate({"text": "t", "note": "v"}).note))
    out["sub.validate_json"] = call(lambda: NotedText.model_validate_json('{"text":"t","note":"v"}').note)
    out["sub.fields"] = call(lambda: list(NotedText.model_fields))
    out["sub.fields_set"] = call(lambda: sorted(s.model_fields_set))
    out["sub.fields_set_default"] = call(lambda: sorted(NotedText(text="a").model_fields_set))
    out["sub.set_frozen"] = call(lambda: setattr(s, "note", "w"))
    out["sub.bad_note"] = call(lambda: NotedText(text="a", note=3))
    message = Message(role=MessageRole.user, content_blocks=[s], created_at=STAMP)
    out["sub.in_message.type"] = call(lambda: type(message.content_blocks[0]).__name__)
    out["sub.in_message.same"] = call(lambda: message.content_blocks[0] is s)
    out["sub.in_message.dump"] = call(lambda: message.model_dump()["content_blocks"])
    out["sub.in_message.validate"] = call(lambda: type(Message.model_validate(
        {"role": "user", "content_blocks": [s], "created_at": STAMP}).content_blocks[0]).__name__)
    out["sub.in_message.plain_sub"] = call(lambda: type(Message(
        role="user", content_blocks=[PlainSub(text="p")], created_at=STAMP).content_blocks[0]).__name__)
    out["sub.in_request"] = call(lambda: type(LLMRequest(model="m", messages=[message]).messages[0]
                                              .content_blocks[0]).__name__)
    out["sub.schema_props"] = call(lambda: sorted(NotedText.model_json_schema()["properties"]))
    out["sub.isinstance"] = call(lambda: isinstance(s, TextBlock))
    out["sub.kind"] = call(lambda: s.kind == ContentBlockKind.text)
    t = TaggedRecord(tool_call_id="r", name="n", arguments_json="{}", success=True, tags=["x"])
    out["sub2.dump"] = call(lambda: t.model_dump())
    out["sub2.fields_set"] = call(lambda: sorted(t.model_fields_set))
    out["sub2.eq_base"] = call(lambda: t == ToolCallRecord(tool_call_id="r", name="n", arguments_json="{}", success=True))
    out["sub2.hash"] = call(lambda: hash(t))
    out["sub2.deepcopy"] = call(lambda: (type(copy.deepcopy(t)).__name__, copy.deepcopy(t).tags,
                                         copy.deepcopy(t).tags is t.tags))
    out["sub2.copy_shares_tags"] = call(lambda: t.model_copy().tags is t.tags)
    out["sub2.exclude_defaults"] = call(lambda: t.model_dump(exclude_defaults=True))
    out["sub2.exclude_none"] = call(lambda: t.model_dump(exclude_none=True))
    out["sub2.include"] = call(lambda: t.model_dump(include={"name", "tags"}))
    built = TaggedRecord.model_construct(tool_call_id="r", name="n", arguments_json="{}", success=True, tags=["q"])
    out["sub2.construct"] = call(lambda: (type(built).__name__, built.tags, built.weight, sorted(built.model_fields_set)))
    out["sub2.construct.dump_unset"] = call(lambda: built.model_dump(exclude_unset=True))


class HostLike(LoopConstants):
    extra_knob: int = 3
    tags: list[str] = []


def constants_subclass_matrix(out: dict[str, Any]) -> None:
    h = HostLike(max_turns_per_run=5, tags=["a"])
    picked = {"max_turns_per_run", "model_context_window", "extra_knob", "tags"}
    out["hostlike.dump"] = call(lambda: h.model_dump(include=picked))
    out["hostlike.fields_set"] = call(lambda: sorted(h.model_fields_set))
    copied = h.model_copy(update={"max_turns_per_run": 9, "extra_knob": 4})
    out["hostlike.copy"] = call(lambda: (type(copied).__name__, copied.max_turns_per_run, copied.extra_knob,
                                         sorted(copied.model_fields_set), copied.model_dump(include=picked)))
    out["hostlike.copy.json"] = call(lambda: json.loads(copied.model_dump_json(include=picked)))
    out["hostlike.copy.shares"] = call(lambda: h.model_copy().tags is h.tags)
    out["hostlike.deep.shares"] = call(lambda: h.model_copy(deep=True).tags is h.tags)
    out["hostlike.deepcopy"] = call(lambda: (type(copy.deepcopy(h)).__name__, copy.deepcopy(h) == h))
    out["hostlike.copy.eq"] = call(lambda: (h.model_copy() == h, copied == h))
    out["hostlike.copy.bad_type"] = call(lambda: h.model_copy(update={"max_turns_per_run": "many"}).max_turns_per_run)
    out["hostlike.copy.bad_type.dump"] = call(lambda: h.model_copy(update={"max_turns_per_run": "many"}).model_dump(
        include={"max_turns_per_run"}))
    out["rc.copy.bad_type"] = call(lambda: LoopConstants().model_copy(update={"max_turns_per_run": "many"}).model_dump(
        include={"max_turns_per_run"}))
    validated = LoopConstants.model_validate({"max_turns_per_run": 3, "tool_deferral_mode": "off"})
    out["rc.validated.unset"] = call(lambda: validated.model_dump(exclude_unset=True))
    out["rc.validated.fields_set"] = call(lambda: sorted(validated.model_fields_set))
    out["rc.validated.copy.unset"] = call(lambda: validated.model_copy(update={"model_context_window": 9000})
                                          .model_dump(exclude_unset=True))


def main() -> None:
    out: dict[str, Any] = {}
    for part in (dump_matrix, copy_matrix, hash_matrix, construct_matrix, subclass_matrix, constants_subclass_matrix):
        part(out)
    print(json.dumps(out, sort_keys=True))


if __name__ == "__main__":
    main()
