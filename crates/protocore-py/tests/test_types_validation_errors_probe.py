# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The refusals ``test_types_validation_errors.py`` compares, made of every model.

Run as a script in one of two modes:

``cases <pinned tree> <out.json>``
    imports the pinned package, finds every Pydantic model its modules declare
    and writes the bad inputs for each: no fields at all, each required field
    left out, an unknown field, every field given each value of ``PALETTE``
    (``None`` among them) over a valid input, a nested model one and two levels
    down given the same, and every field wrong at once. Only an input the pin
    refuses is kept, so each case is a refusal; the valid input is built from
    the field annotations and checked against the pin first.

``answer [<pinned tree>] <cases.json> <out.json>``
    answers every case with the package ``sys.path`` finds - the pin when its
    tree is given, the installed wheel otherwise - through the constructor,
    ``model_validate`` and ``model_validate_json``, and writes, per case, the
    exception's type, ``title``, ``error_count()``, ``errors()`` (urls
    included), ``str()`` and ``repr()`` - reduced to plain data, ``repr`` of
    what JSON cannot hold - plus the models the package makes natively.

Collected by pytest it asks nothing (no test functions).
"""
from __future__ import annotations

import enum
import importlib
import json
import pkgutil
import sys
import types
import typing
import warnings
from datetime import datetime
from typing import Any

warnings.simplefilter("ignore")

# Values every field is given in turn. JSON data only, so the JSON reading
# gets the same input.
PALETTE: list[Any] = [None, 12345, "zz-not-valid", 1.5, True, [], {}, [12345], {"zz": 12345}]
STAMP = "2026-01-02T03:04:05Z"
MODES = ("init", "validate", "json")


def _nested(depth: int) -> Any:
    value: Any = 1
    for _ in range(depth):
        value = {"k": value}
    return value


# Values of the right type that a validator of the pin running after a
# field's type refuses: a blank or padded identifier, a media type that is no
# image, text past each cap, a non-finite float or runaway nesting inside a
# mapping, more images than a result carries. Each field the pin validates
# after its type is given each in turn, alone and beside a value of the wrong
# type in another field, and a case stays only where the pin refuses it.
AFTER_PALETTE: list[Any] = [
    "",
    " padded ",
    "text/plain",
    "x" * (128 * 1024 + 1),
    "\u00e9" * (25_000 + 1),
    {"k": float("nan")},
    {"k": [1.5, float("inf")]},
    _nested(201),
    [{"blob_ref": "b"}] * 17,
]


def models(package: Any) -> list[tuple[str, type]]:
    """Every model class a module of the package declares, by qualified name."""
    import pydantic

    found = []
    for info in sorted(pkgutil.walk_packages(package.__path__, "protocore."), key=lambda i: i.name):
        if any(part in info.name for part in (".testing", "tests_support", ".conformance", "._rs")):
            continue
        try:
            module = importlib.import_module(info.name)
        except BaseException:  # noqa: BLE001 - a module that needs an extra
            continue
        for name, obj in sorted(vars(module).items()):
            if not isinstance(obj, type) or obj.__module__ != info.name or obj.__qualname__ != name:
                continue
            if (pydantic.BaseModel in obj.__mro__ and obj is not pydantic.BaseModel) or (
                    hasattr(obj, "model_fields") and hasattr(obj, "model_validate")
                    and hasattr(obj, "model_validate_json")):
                found.append((f"{info.name}.{name}", obj))
    return found


def is_native(cls: type) -> bool:
    import pydantic

    return pydantic.BaseModel not in cls.__mro__


# ------------------------------------------------------------------ cases


def _members(hint: Any) -> list[Any]:
    origin = typing.get_origin(hint)
    if origin is typing.Union or origin is types.UnionType:
        return list(typing.get_args(hint))
    return [hint]


def _strip(hint: Any) -> Any:
    while typing.get_origin(hint) is typing.Annotated:
        hint = typing.get_args(hint)[0]
    return hint


def _is_model(hint: Any) -> bool:
    import pydantic

    return isinstance(hint, type) and issubclass(hint, pydantic.BaseModel)


def sample(hint: Any, depth: int = 0) -> Any:
    """A value of ``hint`` as plain data, the simplest one there is."""
    hint = _strip(hint)
    if depth > 6:
        return None
    members = [m for m in _members(hint) if m is not type(None)]
    if len(members) != len(_members(hint)) and not members:
        return None
    if len(members) > 1 or (members and members[0] is not hint):
        return sample(members[0], depth + 1)
    origin = typing.get_origin(hint)
    args = typing.get_args(hint)
    if hint is Any or hint is object:
        return "x"
    if origin is typing.Literal:
        return args[0].value if isinstance(args[0], enum.Enum) else args[0]
    if isinstance(hint, type) and issubclass(hint, enum.Enum):
        return next(iter(hint)).value
    if hint is bool:
        return True
    if hint is int:
        return 1
    if hint is float:
        return 1.0
    if hint is str:
        return "x"
    if hint is bytes:
        return "eA=="
    if hint is datetime:
        return STAMP
    if _is_model(hint):
        return ok_input(hint, depth + 1)
    if origin in (list, tuple, set, frozenset) or (origin is not None and getattr(origin, "__name__", "") in (
            "Sequence", "Iterable", "MutableSequence")):
        return []
    if origin in (dict,) or (origin is not None and getattr(origin, "__name__", "") in ("Mapping", "MutableMapping")):
        return {}
    if hint in (list, tuple, set, frozenset):
        return []
    if hint is dict:
        return {}
    return "x"


# Valid inputs of the models whose own checks refuse the simplest values (a
# relation of one constant, a root origin at depth 1, an empty question list).
VALID: dict[str, dict[str, Any]] = {
    "CrossGroupInvariant": {"key": "x", "fields": ["a", "b"], "message": "x", "groups": ["g", "h"]},
    "GroupInvariant": {"key": "x", "fields": ["a", "b"], "message": "x"},
    "_Invariant": {"key": "x", "fields": ["a", "b"], "message": "x"},
    "RunTreeOrigin": {"run_id": "x", "root_run_id": "x", "depth": 0},
    "InheritedEvidencePrefix": {"source_id": "x", "record_ids": ["r"], "digest": "x"},
    "ToolResultImage": {"blob_ref": "b"},
    "AskUserQuestion": {"question": "q", "allow_custom": True},
    "AskUserInput": {"questions": [{"question": "q", "allow_custom": True}]},
}


def ok_input(cls: type, depth: int = 0) -> dict[str, Any]:
    """The required fields of ``cls``, each given its simplest value."""
    if cls.__name__ in VALID:
        return dict(VALID[cls.__name__])
    if cls.__name__ == "AskUserOutput":
        answer = typing.get_args(cls.model_fields["answers"].annotation)[0]
        return {"answers": [ok_input(answer, depth + 1)]}
    return {name: sample(info.annotation, depth) for name, info in cls.model_fields.items() if info.is_required()}


def refused(cls: type, data: dict[str, Any]) -> bool:
    try:
        cls.model_validate(data)
    except Exception:  # noqa: BLE001 - any refusal, a model check's included
        return True
    return False


def valid_input(cls: type) -> dict[str, Any] | None:
    """A mapping the pin validates ``cls`` from, or ``None`` when the simplest one is refused."""
    data = ok_input(cls)
    if not refused(cls, data):
        return data
    # Ask for the optional fields too: a model check may want one of them.
    full = {name: sample(info.annotation) for name, info in cls.model_fields.items()}
    if not refused(cls, full):
        return full
    return None


def nested_fields(cls: type) -> list[tuple[str, type, Any]]:
    """Fields that hold a model: the field, the model, and how a value of it is placed (``one``, ``list``, ``dict``)."""
    out = []
    for name, info in cls.model_fields.items():
        hint = _strip(info.annotation)
        for member in _members(hint):
            member = _strip(member)
            origin = typing.get_origin(member)
            args = typing.get_args(member)
            if _is_model(member):
                out.append((name, member, "one"))
            elif origin in (list, tuple) or getattr(origin, "__name__", "") == "Sequence":
                if args and _is_model(_strip(args[0])):
                    out.append((name, _strip(args[0]), "list"))
            elif origin is dict or getattr(origin, "__name__", "") == "Mapping":
                if len(args) == 2 and _is_model(_strip(args[1])):
                    out.append((name, _strip(args[1]), "dict"))
    return out


def place(value: Any, how: str) -> Any:
    return {"one": value, "list": [value], "dict": {"k": value}}[how]


def make_cases(tree: str) -> dict[str, Any]:
    sys.path.insert(0, tree)
    import protocore

    cases: list[dict[str, Any]] = []
    skipped: dict[str, str] = {}
    found = models(protocore)
    by_class = {cls: qual for qual, cls in found}

    def add(qual: str, kind: str, data: dict[str, Any]) -> None:
        cls = dict(found)[qual]
        if refused(cls, data):
            cases.append({"model": qual, "case": kind, "input": data})

    for qual, cls in found:
        fields = cls.model_fields
        extra = cls.model_config.get("extra")
        add(qual, "empty", {})
        add(qual, "unknown", {"zz_probe": 1})
        valid = valid_input(cls)
        if valid is None:
            skipped[qual] = "no valid input from the annotations"
            continue
        for name in fields:
            if name in valid:
                add(qual, f"missing:{name}", {k: v for k, v in valid.items() if k != name})
        add(qual, "unknown+valid", {**valid, "zz_probe": 1})
        if extra != "forbid":
            add(qual, "unknown+missing", {"zz_probe": 1, **{k: v for k, v in list(valid.items())[1:]}})
        for name in fields:
            for at, value in enumerate(PALETTE):
                add(qual, f"value:{name}:{at}", {**valid, name: value})
        add(qual, "all-wrong", {**{name: 12345 for name in fields}, "zz_probe": [1]})
        after = [field for decorator in cls.__pydantic_decorators__.field_validators.values()
                 if decorator.info.mode == "after" for field in decorator.info.fields]
        for name in after:
            other = next((field for field in fields if field != name), None)
            for at, value in enumerate(AFTER_PALETTE):
                add(qual, f"after:{name}:{at}", {**valid, name: value})
                if other is not None:
                    add(qual, f"after+wrong:{name}:{at}", {**valid, name: value, other: 12345})
        for name, inner, how in nested_fields(cls):
            inner_valid = valid_input(inner)
            if inner_valid is None:
                continue
            add(qual, f"nested:{name}:empty", {**valid, name: place({}, how)})
            add(qual, f"nested:{name}:unknown", {**valid, name: place({**inner_valid, "zz_probe": 1}, how)})
            for field in inner.model_fields:
                for at in (0, 1, 2):
                    add(qual, f"nested:{name}.{field}:{at}",
                        {**valid, name: place({**inner_valid, field: PALETTE[at]}, how)})
            for deeper, innermost, how2 in nested_fields(inner):
                deepest_valid = valid_input(innermost)
                if deepest_valid is None:
                    continue
                add(qual, f"nested2:{name}.{deeper}:empty",
                    {**valid, name: place({**inner_valid, deeper: place({}, how2)}, how)})
                for field in innermost.model_fields:
                    add(qual, f"nested2:{name}.{deeper}.{field}:1",
                        {**valid, name: place({**inner_valid, deeper: place({**deepest_valid, field: PALETTE[1]},
                                                                             how2)}, how)})
    del by_class
    return {"models": [qual for qual, _ in found], "cases": cases, "skipped": skipped}


# ----------------------------------------------------------------- answers


def plain(value: Any) -> Any:
    if value is None or isinstance(value, (bool, int, str)):
        return value
    if isinstance(value, float):
        return repr(value)
    if isinstance(value, (list, tuple)):
        return {"<seq>": type(value).__name__, "items": [plain(v) for v in value]}
    if isinstance(value, dict):
        return {"<dict>": [[plain(k), plain(v)] for k, v in value.items()]}
    return {"<repr>": repr(value)}


def answer_one(cls: type, mode: str, data: dict[str, Any]) -> Any:
    try:
        if mode == "init":
            cls(**data)
        elif mode == "validate":
            cls.model_validate(data)
        else:
            cls.model_validate_json(json.dumps(data))
    except Exception as exc:  # noqa: BLE001 - every refusal is an answer
        out: dict[str, Any] = {"type": f"{type(exc).__module__}.{type(exc).__qualname__}"}
        if hasattr(exc, "errors") and hasattr(exc, "title"):
            out["title"] = exc.title
            out["count"] = exc.error_count()
            out["errors"] = plain(exc.errors())
            out["repr"] = repr(exc)
        out["str"] = str(exc)
        return out
    return "accepted"


def answer(tree: str | None, cases_path: str) -> dict[str, Any]:
    if tree:
        sys.path.insert(0, tree)
    import protocore

    spec = json.loads(open(cases_path, encoding="utf-8").read())
    found = dict(models(protocore))
    answers: dict[str, Any] = {}
    for case in spec["cases"]:
        cls = found.get(case["model"])
        for mode in MODES:
            key = f"{case['model']}|{case['case']}|{mode}"
            answers[key] = "no such model" if cls is None else answer_one(cls, mode, case["input"])
    return {
        "native": sorted(qual for qual, cls in found.items() if is_native(cls)),
        "models": sorted(found),
        "answers": answers,
    }


if __name__ == "__main__":
    if sys.argv[1] == "cases":
        result = make_cases(sys.argv[2])
        out = sys.argv[3]
    else:
        tree, cases_path, out = (sys.argv[2], sys.argv[3], sys.argv[4]) if len(sys.argv) == 5 else (
            None, sys.argv[2], sys.argv[3])
        result = answer(tree, cases_path)
    with open(out, "w", encoding="utf-8") as handle:
        json.dump(result, handle)
