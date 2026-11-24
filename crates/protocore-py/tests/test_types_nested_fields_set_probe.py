# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``model_fields_set`` of a model nested in another: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_nested_fields_set.py`` runs it on the reference
interpreter and on the wheel and compares.

For every model of the package that holds another model in a field (a content
block of a ``Message``, an image of a tool result, a record of a ledger, ...)
a sample is made from the required fields alone, and the nested models are
read back after each way an outer model is made (keywords, ``model_validate``
of a dictionary, of an instance, of JSON text, ``model_copy``, ``deepcopy``,
a pickle, ``model_construct``): the answer is the fields each nested model
says were set, by their path.
"""
from __future__ import annotations

import copy
import datetime
import enum
import importlib
import json
import pickle
import sys
import types
import typing
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

MODULES = (
    "contracts.attempt_ledger", "contracts.config", "contracts.evidence", "contracts.llm", "contracts.memory",
    "contracts.middleware", "contracts.observability", "contracts.outcome", "contracts.skills", "contracts.tools",
    "contracts.types", "contracts.workspace", "contracts.interrupt", "contracts.snapshot", "tools.ask_user",
)


def is_model_class(obj: Any) -> bool:
    return isinstance(obj, type) and isinstance(getattr(obj, "model_fields", None), dict)


def models() -> dict[str, type]:
    found: dict[str, type] = {}
    for short in MODULES:
        try:
            module = importlib.import_module(f"protocore.{short}")
        except Exception:  # noqa: BLE001
            continue
        for name, obj in vars(module).items():
            if is_model_class(obj) and obj.__module__ == module.__name__:
                found[f"{short}.{name}"] = obj
    return found


def sample(annotation: Any, depth: int = 0) -> Any:
    """A valid value of ``annotation``, made of the required parts of models only."""
    origin = typing.get_origin(annotation)
    args = typing.get_args(annotation)
    if annotation is Any or annotation is object:
        return "x"
    if annotation is type(None):
        return None
    if is_model_class(annotation):
        return required_of(annotation, depth + 1)
    if isinstance(annotation, type) and issubclass(annotation, enum.Enum):
        return next(iter(annotation))
    if annotation is bool:
        return True
    if annotation is int:
        return 1
    if annotation is float:
        return 1.0
    if annotation is str:
        return "x"
    if annotation is bytes:
        return b"x"
    if annotation is datetime.datetime:
        return datetime.datetime(2026, 1, 1, tzinfo=datetime.timezone.utc)
    if origin is typing.Literal:
        return args[0]
    if origin in (typing.Union, types.UnionType):
        non_none = [a for a in args if a is not type(None)]
        for alternative in non_none:
            try:
                return sample(alternative, depth)
            except Exception:  # noqa: BLE001
                continue
        return None
    if origin is typing.Annotated:
        return sample(args[0], depth)
    if origin in (list, set, frozenset) or annotation in (list, set, frozenset):
        return [sample(args[0], depth)] if args and depth < 2 else []
    if origin is tuple:
        return [sample(args[0], depth)] if args and args[-1] is not Ellipsis and depth < 2 else []
    if origin is dict or annotation is dict:
        return {}
    if origin is not None and getattr(origin, "__name__", "") in ("Sequence", "Iterable", "Collection"):
        return [sample(args[0], depth)] if args and depth < 2 else []
    if origin is not None and getattr(origin, "__name__", "") in ("Mapping",):
        return {}
    raise TypeError(f"no sample for {annotation!r}")


def holds_model(annotation: Any, seen: int = 0) -> bool:
    if is_model_class(annotation):
        return True
    return seen < 4 and any(holds_model(arg, seen + 1) for arg in typing.get_args(annotation))


def required_of(cls: type, depth: int = 0) -> dict:
    """The required fields, and every field that holds a model, nested the same way."""
    data: dict = {}
    for name, info in cls.model_fields.items():
        if info.is_required():
            data[name] = sample(info.annotation, depth)
        elif depth < 3 and holds_model(info.annotation):
            try:
                data[name] = sample(info.annotation, depth)
            except Exception:  # noqa: BLE001
                pass
    return data


def fields_set_by_path(value: Any, path: str = "", seen: int = 0) -> dict:
    out: dict = {}
    if seen > 6:
        return out
    if is_model_class(type(value)):
        out[path or "."] = sorted(value.model_fields_set)
        for name in type(value).model_fields:
            try:
                inner = getattr(value, name)
            except Exception:  # noqa: BLE001
                continue
            out.update(fields_set_by_path(inner, f"{path}.{name}", seen + 1))
    elif isinstance(value, (list, tuple)):
        for i, item in enumerate(value):
            out.update(fields_set_by_path(item, f"{path}[{i}]", seen + 1))
    elif isinstance(value, dict):
        for key, item in value.items():
            out.update(fields_set_by_path(item, f"{path}[{key!r}]", seen + 1))
    return out


def answer(read: Callable[[], Any]) -> Any:
    try:
        return {"value": read()}
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__}


def main() -> dict:
    out: dict = {}
    for name, cls in sorted(models().items()):
        if not any(holds_model(info.annotation) for info in cls.model_fields.values()):
            continue
        try:
            data = required_of(cls)
            built = cls(**data)
        except Exception as error:  # noqa: BLE001
            out[f"{name}: sample"] = {"skipped": type(error).__name__}
            continue
        fuller = built.model_dump()
        text = answer(lambda: built.model_dump_json())
        routes: dict[str, Callable[[], Any]] = {
            "keywords": lambda: cls(**data),
            "validate dict": lambda: cls.model_validate(data),
            "validate full dump": lambda: cls.model_validate(fuller),
            "validate json": lambda: cls.model_validate_json(text["value"]),
            "validate instance": lambda: cls.model_validate(built),
            "copy": lambda: built.model_copy(),
            "deepcopy": lambda: copy.deepcopy(built),
            "pickle": lambda: pickle.loads(pickle.dumps(built)),
            "keywords of instances": lambda: cls(**{k: getattr(built, k) for k in data}),
        }
        for route, make in routes.items():
            out[f"{name}: {route}"] = answer(lambda make=make: fields_set_by_path(make()))
    out.update(blocks())
    return out


BLOCKS: dict[str, dict] = {
    "text": {"text": "x"},
    "text with kind": {"kind": "text", "text": "x"},
    "text with visibility": {"text": "x", "visibility": "user"},
    "thinking": {"text": "t", "kind": "thinking"},
    "thinking kindless": {"text": "t"},
    "image ref": {"kind": "image_ref", "blob_ref": "b"},
    "tool use": {"kind": "tool_use", "tool_call_id": "c", "name": "n", "arguments_json": "{}"},
    "tool result": {"kind": "tool_result", "tool_call_id": "c", "content": "x"},
    "tool result without kind": {"tool_call_id": "c", "content": "x"},
    "tool result with error": {"kind": "tool_result", "tool_call_id": "c", "content": "x", "is_error": True},
    "tool result with ref": {"kind": "tool_result", "tool_call_id": "c", "content": "x", "canonical_ref": "r"},
    "tool result with path none": {"kind": "tool_result", "tool_call_id": "c", "content": "x", "path": None,
                                   "canonical_ref": None, "canonical_content": None},
    "tool result with images": {"kind": "tool_result", "tool_call_id": "c", "content": "x",
                                "images": [{"blob_ref": "b"}, {"blob_ref": "c", "mime_type": "image/png", "width": 2}]},
    "tool result with metadata": {"kind": "tool_result", "tool_call_id": "c", "content": "x", "metadata": {"a": {"b": 1}}},
}


def blocks() -> dict:
    """Every kind of block, given as a dictionary in a message, a request and a response."""
    from protocore.contracts.llm import LLMRequest, LLMResponse
    from protocore.contracts.types import Message

    out: dict = {}
    for name, block in BLOCKS.items():
        message = {"role": "user", "content_blocks": [dict(block)]}
        two = {"role": "assistant", "content_blocks": [{"text": "a"}, dict(block)]}
        out[f"block {name}: message"] = answer(lambda: fields_set_by_path(Message.model_validate(message)))
        out[f"block {name}: message keywords"] = answer(lambda: fields_set_by_path(Message(**message)))
        out[f"block {name}: two blocks"] = answer(lambda: fields_set_by_path(Message.model_validate(two)))
        out[f"block {name}: copy"] = answer(lambda: fields_set_by_path(Message.model_validate(message).model_copy()))
        out[f"block {name}: deepcopy"] = answer(lambda: fields_set_by_path(copy.deepcopy(Message.model_validate(message))))
        out[f"block {name}: pickle"] = answer(lambda: fields_set_by_path(pickle.loads(pickle.dumps(Message.model_validate(message)))))
        out[f"block {name}: json"] = answer(lambda: fields_set_by_path(Message.model_validate_json(json.dumps(message))))
        out[f"block {name}: read twice"] = answer(lambda: _twice(Message.model_validate(message)))
        out[f"block {name}: block dump unset"] = answer(
            lambda: Message.model_validate(message).content_blocks[0].model_dump(exclude_unset=True, mode="json"))
        out[f"block {name}: request"] = answer(
            lambda: fields_set_by_path(LLMRequest.model_validate({"model": "m", "messages": [message]})))
        out[f"block {name}: response"] = answer(
            lambda: fields_set_by_path(LLMResponse.model_validate({"message": {**message, "role": "assistant"}, "stop_reason": "end_turn", "usage": {}})))
        out[f"block {name}: block alone"] = answer(
            lambda: sorted(type(Message.model_validate(message).content_blocks[0]).model_validate(block).model_fields_set))
        out[f"block {name}: block rebuilt from the read one"] = answer(
            lambda: fields_set_by_path(Message(role="user", content_blocks=list(Message.model_validate(message).content_blocks))))
        out[f"block {name}: model_copy update"] = answer(
            lambda: fields_set_by_path(Message.model_validate(message).model_copy(update={"reasoning_content": "r"})))
    return out


def _twice(message: Any) -> Any:
    first = message.content_blocks[0]
    again = message.content_blocks[0]
    return [first is again, sorted(first.model_fields_set), sorted(again.model_fields_set)]


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True, default=str))
