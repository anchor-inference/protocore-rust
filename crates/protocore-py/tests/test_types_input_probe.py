# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a model takes as input, asked of the pin and of the wheel alike.

Run as a script, never collected: ``python -P test_types_input_probe.py
[pinned-tree] [cases.json]`` prints one JSON object of answers. With a pinned
tree on the path it answers from the pin (Pydantic) and writes the nested
cases it found by reading the pin's annotations to ``cases.json``; without
one it answers from the installed wheel the cases of that file.
``test_types_input.py`` compares the two.
"""
from __future__ import annotations

import collections
import collections.abc
import json
import re
import sys
import types
import typing
from pathlib import Path
from typing import Any

SCRIPT = __name__ == "__main__"
PIN = SCRIPT and len(sys.argv) > 1 and sys.argv[1] != "-"
if PIN:
    sys.path.insert(0, sys.argv[1])
CASES = Path(sys.argv[2]) if SCRIPT and len(sys.argv) > 2 else None

import importlib  # noqa: E402

import pydantic  # noqa: E402
import pydantic_core  # noqa: E402

CATALOG = Path(__file__).resolve().parents[1] / "src" / "types" / "model_catalog.rs"

#: (module, class, a valid mapping, kind). The kinds only name what the model is.
TOP: list[tuple[str, str, dict[str, Any], str]] = [
    ("protocore.contracts.types", "TextBlock", {"text": "a"}, "frozen"),
    ("protocore.contracts.types", "ToolCallRecord", {"tool_call_id": "c", "name": "n", "arguments_json": "{}", "success": True}, "frozen"),
    ("protocore.contracts.types", "Message", {"role": "user", "content_blocks": [{"kind": "text", "text": "a"}]}, "frozen, mirror"),
    ("protocore.contracts.types", "RunState", {"run_id": "r", "tenant_id": "t", "status": "running"}, "mutable"),
    ("protocore.contracts.llm", "LLMObservabilityContext", {"tenant_id": "x", "run_id": "y"}, "frozen, all optional"),
    ("protocore.contracts.llm", "LLMRequest", {"model": "m", "messages": []}, "frozen, mirror"),
    ("protocore.contracts.llm", "LLMResponse", {"message": {"role": "assistant", "content_blocks": []}, "stop_reason": "end_turn"}, "frozen, mirror"),
    ("protocore.contracts.tool_registry", "ToolVisibilityPolicy", {}, "frozen, all optional"),
    ("protocore.contracts.tool_registry", "ToolGroup", {"name": "n"}, "frozen"),
    ("protocore.contracts.runtime_constants", "LoopConstants", {}, "frozen, 260 fields"),
]


class Odd(collections.abc.Mapping):
    """A mapping that is not a dict."""

    def __init__(self, data):
        self._data = data

    def __getitem__(self, key):
        return self._data[key]

    def __iter__(self):
        return iter(self._data)

    def __len__(self):
        return len(self._data)


def normal(error: pydantic_core.ValidationError, value: Any = None) -> list:
    return [
        [x["type"], list(x["loc"]), x["msg"], x.get("ctx"), x["input"] is value]
        for x in error.errors()
    ]


def answer(call, value: Any = None) -> list:
    try:
        made = call()
    except pydantic_core.ValidationError as error:
        return ["ValidationError", error.title, normal(error, value)]
    except Exception as error:  # noqa: BLE001 - the probe reports what it gets
        return [type(error).__name__, str(error)[:200]]
    return ["ok", type(made).__name__, made is value]


def load(module: str, name: str):
    try:
        return getattr(importlib.import_module(module), name)
    except Exception:  # noqa: BLE001
        return None


def built(cls) -> bool:
    try:
        cls.model_validate  # noqa: B018
    except Exception:  # noqa: BLE001
        return False
    return True


def other_instance(avoid: str):
    from protocore.contracts.types import TextBlock, ToolCallRecord

    if avoid == "ToolCallRecord":
        return TextBlock(text="a")
    return ToolCallRecord(tool_call_id="c", name="n", arguments_json="{}", success=True)


def top_inputs(cls, valid: dict, out: dict, key: str) -> None:
    name = cls.__name__
    own = cls.model_validate(valid)

    class Plain(cls):  # a Python subclass with no fields
        pass

    class Noted(cls):  # a Python subclass with a field of its own
        note: str = ""

    inputs: dict[str, Any] = {
        "list": [], "tuple": (), "list1": ["x"], "list2": ["x", "y"], "str": "s", "int": 1, "float": 1.5,
        "bool": True, "none": None, "bytes": b"x", "set": {1}, "generator": (x for x in ()),
        "other_model": other_instance(name), "valid": dict(valid), "empty": {},
        "dict_subclass": collections.OrderedDict(valid), "mappingproxy": types.MappingProxyType(dict(valid)),
        "mapping": Odd(valid), "instance": own, "subclass_instance": Plain.model_validate(valid),
        "class": cls,
    }
    for label, value in inputs.items():
        out[f"{key}.validate.{label}"] = answer(lambda v=value: cls.model_validate(v), value)
        out[f"{key}.noted.{label}"] = answer(lambda v=value: Noted.model_validate(v), value)
        out[f"{key}.plain.{label}"] = answer(lambda v=value: Plain.model_validate(v), value)
    for label, text in {"list": "[]", "list1": '["x"]', "str": '"s"', "int": "1", "null": "null", "true": "true",
                        "valid": json.dumps(valid), "empty": "{}"}.items():
        out[f"{key}.json.{label}"] = answer(lambda t=text: cls.model_validate_json(t))
        out[f"{key}.noted_json.{label}"] = answer(lambda t=text: Noted.model_validate_json(t))
    out[f"{key}.positional"] = answer(lambda: cls("x"))
    out[f"{key}.positional_list"] = answer(lambda: cls([]))
    out[f"{key}.keywords"] = answer(lambda: cls(**valid))


def refs(annotation) -> tuple | None:
    """The models an annotation holds and how: ('model', cls), ('seq', x), ('map', x), ('union', [x])."""
    origin = typing.get_origin(annotation)
    args = typing.get_args(annotation)
    if origin is typing.Annotated:
        return refs(args[0])
    if isinstance(annotation, type) and issubclass(annotation, pydantic.BaseModel):
        return ("model", annotation)
    if origin in (typing.Union, types.UnionType):
        members = [m for m in map(refs, (a for a in args if a is not type(None))) if m]
        if len(members) == 1:
            return members[0]
        return ("union", members) if members else None
    if origin in (list, tuple, collections.abc.Sequence, set, frozenset) and args:
        inner = refs(args[0])
        return ("seq", inner) if inner else None
    if origin is dict and len(args) == 2:
        inner = refs(args[1])
        return ("map", inner) if inner else None
    return None


def payload(shape: tuple, bad: Any):
    if shape[0] == "seq":
        return [bad]
    if shape[0] == "map":
        return {"k": bad}
    return bad


def declared_class(shape: tuple) -> str:
    while shape[0] in ("seq", "map"):
        shape = shape[1]
    return shape[1].__name__ if shape[0] == "model" else ""


def find_cases() -> list[dict]:
    pairs = re.findall(r'ModelSpec \{\n\s+name: "(\w+)",\n\s+module: "([\w.]+)"', CATALOG.read_text())
    found = []
    for name, module in pairs:
        cls = load(module, name)
        if cls is None or not hasattr(cls, "model_fields"):
            continue
        for field, info in cls.model_fields.items():
            shape = refs(info.annotation)
            if shape is not None:
                found.append({"module": module, "model": name, "field": field, "shape": shape[0],
                              "declared": declared_class(shape)})
    return found


BADS = ("list", "tuple", "list1", "str", "int", "none", "other_model", "empty", "bytes")


def bad_value(label: str, declared: str):
    return {"list": [], "tuple": (), "list1": ["x"], "str": "s", "int": 1, "none": None, "bytes": b"x",
            "empty": {}, "other_model": other_instance(declared)}[label]


def wrapped(shape: str, bad: Any):
    return [bad] if shape == "seq" else {"k": bad} if shape == "map" else bad


def kept(error: pydantic_core.ValidationError, field: str, bad: Any, json_mode: bool) -> list:
    """The model_type lines under `field`, which are what the cases ask about."""
    return [
        [x["type"], list(x["loc"]), x["msg"], x.get("ctx"), (x["input"] == bad) if json_mode else (x["input"] is bad)]
        for x in error.errors()
        if x["type"] == "model_type" and x["loc"] and x["loc"][0] == field
    ]


def nested(case: dict, out: dict) -> None:
    cls = load(case["module"], case["model"])
    if cls is None or not built(cls):
        out[f"nested.{case['model']}.{case['field']}"] = ["unbuilt"]
        return
    for label in BADS:
        bad = bad_value(label, case["declared"])
        data = {case["field"]: wrapped(case["shape"], bad)}
        key = f"nested.{case['model']}.{case['field']}.{label}"
        for how, call in (("validate", lambda: cls.model_validate(data)), ("keywords", lambda: cls(**data))):
            try:
                call()
                out[f"{key}.{how}"] = ["ok"]
            except pydantic_core.ValidationError as error:
                out[f"{key}.{how}"] = ["VE", kept(error, case["field"], bad, False)]
            except Exception as error:  # noqa: BLE001
                out[f"{key}.{how}"] = [type(error).__name__, str(error)[:120]]
        if label in ("list", "list1", "str", "int", "none", "empty"):
            text = json.dumps(data)
            try:
                cls.model_validate_json(text)
                out[f"{key}.json"] = ["ok"]
            except pydantic_core.ValidationError as error:
                out[f"{key}.json"] = ["VE", kept(error, case["field"], bad, True)]
            except Exception as error:  # noqa: BLE001
                out[f"{key}.json"] = [type(error).__name__, str(error)[:120]]


def main() -> None:
    out: dict[str, Any] = {}
    for module, name, valid, kind in TOP:
        cls = load(module, name)
        if cls is None or not built(cls):
            out[f"top.{name}"] = ["unbuilt"]
            continue
        out[f"top.{name}"] = [kind]
        top_inputs(cls, valid, out, f"top.{name}")
    if PIN:
        cases = find_cases()
        CASES.write_text(json.dumps(cases))
    else:
        cases = json.loads(CASES.read_text())
    for case in cases:
        nested(case, out)
    out["_cases"] = len(cases)
    json.dump(out, sys.stdout, default=repr)


if SCRIPT:
    main()
