# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions ``test_types_subclass_tails.py`` asks of a model implementation.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. It asks what a
host's subclass of a model meets: ``model_config`` of every model and of a
subclass that states its own; the error of a subclass's constructor; a
subclass's own ``@model_serializer`` over a model that has one; and what the
``info`` a subclass's validators and serializers are handed says. Collected
by pytest it asks nothing.
"""
from __future__ import annotations

import datetime
import enum
import importlib
import json
import pkgutil
import sys
import warnings
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

from pydantic import (  # noqa: E402
    ConfigDict,
    ValidationError,
    field_serializer,
    field_validator,
    model_serializer,
    model_validator,
)

import protocore  # noqa: E402
from protocore.contracts.runtime_constants import LoopConstants  # noqa: E402
from protocore.contracts.types import (  # noqa: E402
    Message,
    MessageRole,
    TextBlock,
    ToolResultBlock,
    ToolResultImage,
    ToolUseBlock,
)

STAMP = datetime.datetime(2026, 1, 2, 3, 4, 5, tzinfo=datetime.timezone.utc)


def plain(value: Any) -> Any:
    if isinstance(value, enum.Enum):
        return ["enum", type(value).__name__, plain(value.value)]
    if isinstance(value, datetime.datetime):
        return ["datetime", value.isoformat()]
    if isinstance(value, bytes):
        return ["bytes", value.hex()]
    if isinstance(value, dict):
        return {str(key): plain(item) for key, item in value.items()}
    if isinstance(value, (set, frozenset)):
        return ["set", sorted(map(repr, value))]
    if isinstance(value, tuple):
        return ["tuple", [plain(item) for item in value]]
    if isinstance(value, list):
        return [plain(item) for item in value]
    if isinstance(value, (str, int, float, bool)) or value is None:
        return value
    if hasattr(type(value), "model_fields"):
        return ["model", type(value).__name__]
    return ["repr", repr(value)]


def answer(call: Any) -> Any:
    try:
        return {"value": plain(call())}
    except ValidationError as error:
        return {"raised": "ValidationError", "title": error.title, "str": str(error).splitlines()[0],
                "errors": plain([{k: line[k] for k in ("type", "loc", "msg")} for line in error.errors()])}
    except Exception as error:  # noqa: BLE001 - the type is the answer
        return {"raised": type(error).__name__}


ANSWERS: dict[str, Any] = {}


def ask(name: str, call: Any) -> None:
    ANSWERS[name] = answer(call)


# ---------------------------------------------------------------- model_config


def _models() -> list[type]:
    found = {}
    for info in pkgutil.walk_packages(protocore.__path__, "protocore."):
        if any(part in info.name for part in (".testing", "tests_support", ".conformance", "_rs")):
            continue
        try:
            module = importlib.import_module(info.name)
        except Exception:  # noqa: BLE001 - a module that does not import has no models
            continue
        for value in vars(module).values():
            if (isinstance(value, type) and value.__module__ == info.name
                    and hasattr(value, "model_fields") and hasattr(value, "model_validate")):
                found[f"{value.__module__}.{value.__qualname__}"] = value
    return [found[name] for name in sorted(found)]


for model in _models():
    ask(f"config:{model.__module__}.{model.__qualname__}", lambda model=model: dict(model.model_config))


class StrippedMessage(Message):
    model_config = ConfigDict(str_strip_whitespace=True)


class PlainText(TextBlock):
    pass


class StrictConstants(LoopConstants):
    model_config = ConfigDict(str_strip_whitespace=True)


ask("config:subclass-own", lambda: dict(StrippedMessage.model_config))
ask("config:constants-subclass", lambda: dict(StrictConstants.model_config))
ask("config:own-mapping", lambda: StrippedMessage.model_config is not Message.model_config)
ask("config:subclass-plain", lambda: dict(PlainText.model_config))
ask("config:is-a-dict", lambda: type(Message.model_config).__name__)

# ---------------------------------------------------------------- the constructor's error


class NotedText(TextBlock):
    note: str = "n"


class CheckedUse(ToolUseBlock):
    @field_validator("name")
    @classmethod
    def _named(cls, value: str) -> str:
        return value


ask("init:plain-missing", lambda: PlainText())
ask("init:plain-wrong", lambda: PlainText(text=1))
ask("init:fields-native-wrong", lambda: NotedText(text=1))
ask("init:fields-own-wrong", lambda: NotedText(text="t", note=1))
ask("init:decorated-missing", lambda: CheckedUse(name="n"))
ask("init:message-sub", lambda: StrippedMessage(role="x"))
ask("validate:plain-missing", lambda: PlainText.model_validate({}))
ask("validate-json:plain-missing", lambda: PlainText.model_validate_json("{}"))
ask("init:plain-ok", lambda: PlainText(text="t").model_dump())

# ---------------------------------------------------------------- @model_serializer of a subclass


def _wrap_subclass(base: type) -> type:
    class Wrapped(base):  # type: ignore[valid-type, misc]
        @model_serializer(mode="wrap")
        def _as_is(self, handler: Any) -> Any:
            return handler(self)

    return Wrapped


def _plain_subclass(base: type) -> type:
    class Plain(base):  # type: ignore[valid-type, misc]
        @model_serializer(mode="plain")
        def _own(self) -> Any:
            return {"own": type(self).__name__}

    return Plain


SAMPLES: dict[type, dict[str, Any]] = {
    Message: {"role": MessageRole.user, "content": "hi", "created_at": STAMP},
    ToolResultBlock: {"tool_call_id": "c", "content": "out"},
    ToolResultImage: {"data": b"png!"},
    TextBlock: {"text": "t"},
}

for base, sample in SAMPLES.items():
    wrapped, own = _wrap_subclass(base), _plain_subclass(base)
    name = base.__name__
    ask(f"ser:{name}:wrap", lambda wrapped=wrapped, sample=sample: wrapped(**sample).model_dump())
    ask(f"ser:{name}:wrap-json", lambda wrapped=wrapped, sample=sample: wrapped(**sample).model_dump(mode="json"))
    ask(f"ser:{name}:wrap-json-text",
        lambda wrapped=wrapped, sample=sample: json.loads(wrapped(**sample).model_dump_json()))
    ask(f"ser:{name}:wrap-none", lambda wrapped=wrapped, sample=sample: wrapped(**sample).model_dump(exclude_none=True))
    ask(f"ser:{name}:wrap-defaults",
        lambda wrapped=wrapped, sample=sample: wrapped(**sample).model_dump(exclude_defaults=True))
    ask(f"ser:{name}:wrap-unset",
        lambda wrapped=wrapped, sample=sample: wrapped(**sample).model_dump(exclude_unset=True))
    ask(f"ser:{name}:plain", lambda own=own, sample=sample: own(**sample).model_dump())
    ask(f"ser:{name}:plain-json", lambda own=own, sample=sample: own(**sample).model_dump_json())
    ask(f"ser:{name}:base", lambda base=base, sample=sample: base(**sample).model_dump())

ask("ser:Message:wrap-exclude",
    lambda: _wrap_subclass(Message)(**SAMPLES[Message]).model_dump(exclude={"metadata"}))
ask("ser:Message:wrap-include",
    lambda: _wrap_subclass(Message)(**SAMPLES[Message]).model_dump(include={"role", "reasoning_items"}))
ask("ser:TextBlock:wrap-visible",
    lambda: _wrap_subclass(TextBlock)(text="t", visibility="narration").model_dump(mode="json"))

# ---------------------------------------------------------------- info


SEEN: list[Any] = []


def _validation_info(where: str, info: Any) -> None:
    record: dict[str, Any] = {"where": where, "type": type(info).__name__}
    for attribute in ("mode", "context", "field_name", "data", "config"):
        try:
            record[attribute] = plain(getattr(info, attribute))
        except Exception as error:  # noqa: BLE001 - recorded as what it raised
            record[attribute] = ["raised", type(error).__name__]
    SEEN.append(record)


class Watched(ToolUseBlock):
    weight: int = 0

    @field_validator("arguments_json", "weight", mode="after")
    @classmethod
    def _after(cls, value: Any, info: Any) -> Any:
        _validation_info(f"field-after:{info.field_name}", info)
        return value

    @field_validator("tool_call_id", mode="before")
    @classmethod
    def _before_first(cls, value: Any, info: Any) -> Any:
        _validation_info("field-before-first", info)
        return value

    @model_validator(mode="before")
    @classmethod
    def _model_before(cls, data: Any, info: Any) -> Any:
        _validation_info("model-before", info)
        return data

    @model_validator(mode="after")
    def _model_after(self, info: Any) -> Any:
        _validation_info("model-after", info)
        return self

    @model_validator(mode="wrap")
    @classmethod
    def _model_wrap(cls, data: Any, handler: Any, info: Any) -> Any:
        _validation_info("model-wrap", info)
        return handler(data)


GOOD = {"tool_call_id": "c", "name": "n", "arguments_json": "{}", "weight": 2}


def _watch(call: Any) -> Any:
    SEEN.clear()
    call()
    return list(SEEN)


ask("info:init", lambda: _watch(lambda: Watched(**GOOD)))
ask("info:validate-context", lambda: _watch(lambda: Watched.model_validate(GOOD, context={"who": "host"})))
ask("info:validate-json", lambda: _watch(lambda: Watched.model_validate_json(json.dumps(GOOD))))
ask("info:validate-json-context",
    lambda: _watch(lambda: Watched.model_validate_json(json.dumps(GOOD), context={"k": 1})))


class DataWatched(ToolUseBlock):
    """Validators of later fields reading ``info.data`` after earlier
    fields were given: one earlier field with validators of its own, one
    without, the class's own field last."""

    weight: int = 0

    @field_validator("name", mode="before")
    @classmethod
    def _name_first(cls, value: Any, info: Any) -> Any:
        _validation_info("name-before-1", info)
        return value

    @field_validator("tool_call_id", mode="after")
    @classmethod
    def _id_after(cls, value: Any, info: Any) -> Any:
        _validation_info("id-after", info)
        return value.upper()

    @field_validator("name", mode="before")
    @classmethod
    def _name_second(cls, value: Any, info: Any) -> Any:
        _validation_info("name-before-2", info)
        return value

    @field_validator("name", mode="wrap")
    @classmethod
    def _name_wrap(cls, value: Any, handler: Any, info: Any) -> Any:
        _validation_info("name-wrap", info)
        return handler(value)

    @field_validator("weight", mode="before")
    @classmethod
    def _weight(cls, value: Any, info: Any) -> Any:
        _validation_info("weight-before", info)
        return value


def _made(call: Any) -> Any:
    SEEN.clear()
    try:
        made = call()
        out = {"made": made.model_dump(mode="json")}
    except ValidationError as error:
        out = {"raised": [{k: line[k] for k in ("type", "loc")} for line in error.errors()]}
    return [list(SEEN), plain(out)]


ask("info:data-given", lambda: _made(lambda: DataWatched(**GOOD)))
ask("info:data-validate-json", lambda: _made(lambda: DataWatched.model_validate_json(json.dumps(GOOD))))
ask("info:data-earlier-wrong", lambda: _made(lambda: DataWatched(**{**GOOD, "arguments_json": 5})))
ask("info:data-id-wrong", lambda: _made(lambda: DataWatched(**{**GOOD, "tool_call_id": 7})))
ask("info:data-only-weight", lambda: _made(lambda: DataWatched(tool_call_id="c", name="n", weight="3")))


class StrictWatched(ToolUseBlock):
    model_config = ConfigDict(str_strip_whitespace=True)

    @model_validator(mode="after")
    def _model_after(self, info: Any) -> Any:
        _validation_info("model-after", info)
        return self


ask("info:config-own", lambda: _watch(lambda: StrictWatched(**{k: v for k, v in GOOD.items() if k != "weight"})))

SERIALIZED: list[Any] = []

_SERIALIZATION_ATTRIBUTES = ("include", "exclude", "context", "mode", "by_alias", "exclude_unset",
                             "exclude_defaults", "exclude_none", "exclude_computed_fields", "round_trip",
                             "serialize_as_any", "field_name")


def _serialization_info(where: str, info: Any) -> None:
    record: dict[str, Any] = {"where": where, "type": type(info).__name__,
                              "mode_is_json": info.mode_is_json()}
    for attribute in _SERIALIZATION_ATTRIBUTES:
        try:
            record[attribute] = plain(getattr(info, attribute))
        except Exception as error:  # noqa: BLE001 - recorded as what it raised
            record[attribute] = ["raised", type(error).__name__]
    SERIALIZED.append(record)


class Dumped(ToolUseBlock):
    @field_serializer("name")
    def _name(self, value: str, info: Any) -> str:
        _serialization_info("field", info)
        return value

    @model_serializer(mode="wrap")
    def _whole(self, handler: Any, info: Any) -> Any:
        _serialization_info("model", info)
        return handler(self)


def _dumped(**kwargs: Any) -> Any:
    SERIALIZED.clear()
    Dumped(tool_call_id="c", name="n", arguments_json="{}").model_dump(**kwargs)
    return list(SERIALIZED)


ask("sinfo:plain", lambda: _dumped())
ask("sinfo:json", lambda: _dumped(mode="json"))
ask("sinfo:options", lambda: _dumped(exclude={"arguments_json"}, context={"c": 1}, exclude_none=True,
                                      exclude_defaults=True, by_alias=True, round_trip=True))
ask("sinfo:include", lambda: _dumped(include={"name", "kind"}))

print(json.dumps(ANSWERS, sort_keys=True))
