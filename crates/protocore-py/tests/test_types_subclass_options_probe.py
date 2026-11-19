# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions ``test_types_subclass_options.py`` asks of a model implementation.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. It calls
``model_validate``, ``model_validate_json``, ``model_dump`` and
``model_dump_json`` of a model (``Message``, ``TextBlock``) and of a host's
subclass of it that declares a field of its own, with every keyword option
Pydantic's methods take, each with the values that matter, one at a time.
Collected by pytest it asks nothing.
"""
from __future__ import annotations

import json
import sys
import warnings
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

from pydantic import ValidationError  # noqa: E402

from protocore.contracts.types import Message, TextBlock  # noqa: E402

CREATED = "2026-01-02T03:04:05Z"


class SubMessage(Message):
    extra_count: int = 0


class SubText(TextBlock):
    weight: int = 1


class Attrs:
    """An object with a model's fields as attributes (``from_attributes``)."""

    def __init__(self, **values: Any) -> None:
        self.__dict__.update(values)


#: (class, a valid mapping, the same with a field of the wrong type for strict mode,
#:  the same with an unknown key).
MODELS: list[tuple[type, dict, dict, dict]] = [
    (Message,
     {"role": "user", "content_blocks": [{"kind": "text", "text": "a"}], "created_at": CREATED},
     {"role": "user", "content_blocks": [{"kind": "text", "text": "a"}], "created_at": CREATED},
     {"role": "user", "content_blocks": [], "created_at": CREATED, "unknown_key": 1}),
    (SubMessage,
     {"role": "user", "content_blocks": [{"kind": "text", "text": "a"}], "created_at": CREATED, "extra_count": 2},
     {"role": "user", "content_blocks": [{"kind": "text", "text": "a"}], "created_at": CREATED, "extra_count": "5"},
     {"role": "user", "content_blocks": [], "created_at": CREATED, "unknown_key": 1}),
    (TextBlock, {"text": "a"}, {"text": "a"}, {"text": "a", "unknown_key": 1}),
    (SubText, {"text": "a", "weight": 3}, {"text": "a", "weight": "3"}, {"text": "a", "unknown_key": 1}),
]

VALIDATE_OPTIONS: list[tuple[str, Any]] = [
    ("strict", True), ("strict", False), ("strict", None),
    ("extra", "forbid"), ("extra", "allow"), ("extra", "ignore"), ("extra", None),
    ("from_attributes", True), ("from_attributes", False), ("from_attributes", None),
    ("by_alias", True), ("by_alias", False), ("by_alias", None),
    ("by_name", True), ("by_name", False), ("by_name", None),
    ("context", {"k": 1}), ("context", None),
    ("not_an_option", 1),
]

DUMP_OPTIONS: list[tuple[str, Any]] = [
    ("mode", "json"), ("mode", "python"),
    ("include", {"role", "text", "extra_count", "weight"}), ("exclude", {"metadata", "kind", "weight"}),
    ("context", {"k": 1}), ("by_alias", True), ("by_alias", False),
    ("exclude_unset", True), ("exclude_defaults", True), ("exclude_none", True),
    ("exclude_computed_fields", True), ("round_trip", True), ("warnings", False),
    ("fallback", str), ("serialize_as_any", True), ("polymorphic_serialization", True),
    ("indent", 2), ("ensure_ascii", True), ("not_an_option", 1),
]


def plain(value: Any) -> Any:
    return json.loads(json.dumps(value, default=lambda v: v.isoformat() if hasattr(v, "isoformat") else repr(v)))


def shown(value: Any) -> str:
    return repr(sorted(value)) if isinstance(value, set) else repr(value)


def answer(call) -> list:
    try:
        made = call()
    except ValidationError as error:
        return ["ValidationError", error.title, [[e["type"], list(e["loc"])] for e in error.errors()]]
    except Exception as error:  # noqa: BLE001 - the kind of refusal is the answer
        return [type(error).__name__]
    if isinstance(made, str):
        return ["ok", made]
    if hasattr(made, "model_dump"):
        return ["ok", type(made).__name__, plain(made.model_dump())]
    return ["ok", plain(made)]


def main() -> None:
    out: dict[str, Any] = {}
    for cls, good, typed, unknown in MODELS:
        name = cls.__name__
        instance = cls.model_validate(good)
        for option, value in VALIDATE_OPTIONS:
            key = f"{option}={shown(value)}"
            for label, data in (("good", good), ("typed", typed), ("unknown", unknown)):
                out[f"{name}.model_validate:{label}:{key}"] = answer(
                    lambda data=data: cls.model_validate(data, **{option: value}))
                out[f"{name}.model_validate_json:{label}:{key}"] = answer(
                    lambda data=data: cls.model_validate_json(json.dumps(data), **{option: value}))
            out[f"{name}.model_validate:attributes:{key}"] = answer(
                lambda: cls.model_validate(Attrs(**instance.model_dump()), **{option: value}))
            out[f"{name}.model_validate:instance:{key}"] = answer(
                lambda: cls.model_validate(instance, **{option: value}))
        for option, value in DUMP_OPTIONS:
            key = f"{option}={shown(value)}"
            out[f"{name}.model_dump:{key}"] = answer(lambda: instance.model_dump(**{option: value}))
            out[f"{name}.model_dump_json:{key}"] = answer(lambda: instance.model_dump_json(**{option: value}))
    print(json.dumps(out, sort_keys=True))


if __name__ == "__main__":
    main()
