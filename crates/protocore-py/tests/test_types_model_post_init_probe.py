# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``model_post_init`` of a subclass of a package model: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_model_post_init.py`` runs it on the reference
interpreter and on the wheel and compares.

Each subclass records what its ``model_post_init`` saw (the class, the
``context``, a field it reads) and its validators record when they ran, so an
answer says whether the method was called, with what, and in which order
against the validators, for every way an instance is made: the constructor,
``model_validate`` (with and without ``context``, and of an instance),
``model_validate_json``, ``model_validate_strings``, ``model_construct``, and
the copies (``model_copy``, ``copy``, ``deepcopy``, ``pickle``), which make
an instance without it.
"""
from __future__ import annotations

import copy
import json
import pickle
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

EVENTS: list[Any] = []


def call(read: Callable[[], Any]) -> dict:
    EVENTS.clear()
    try:
        made = read()
        answer: dict = {"class": type(made).__name__}
    except Exception as error:  # noqa: BLE001 - the answer is the error
        answer = {"raised": type(error).__name__, "message": str(error).split("\n")[0]}
    answer["events"] = [list(event) if isinstance(event, tuple) else event for event in EVENTS]
    return answer


def _classes() -> dict[str, tuple[type, dict]]:
    from pydantic import field_validator, model_validator

    from protocore.contracts.attempt_ledger import AttemptLedger
    from protocore.contracts.hooks import HookResult
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import Message

    def seen(self: Any, context: Any, field: str) -> None:
        EVENTS.append(("post_init", type(self).__name__, repr(context), repr(getattr(self, field, None))))

    class Plain(Message):
        def model_post_init(self, context: Any, /) -> None:
            seen(self, context, "role")

    class Deeper(Plain):
        pass

    class WithField(Message):
        tag: str = "t"

        def model_post_init(self, context: Any, /) -> None:
            seen(self, context, "tag")

    class Validated(Message):
        tag: str = "t"

        @field_validator("tag")
        @classmethod
        def _tag(cls, value: str) -> str:
            EVENTS.append("field after")
            return value

        @model_validator(mode="before")
        @classmethod
        def _first(cls, data: Any) -> Any:
            EVENTS.append("model before")
            return data

        @model_validator(mode="after")
        def _last(self) -> Any:
            EVENTS.append("model after")
            return self

        @model_validator(mode="wrap")
        @classmethod
        def _around(cls, data: Any, handler: Any) -> Any:
            EVENTS.append("wrap in")
            made = handler(data)
            EVENTS.append("wrap out")
            return made

        def model_post_init(self, context: Any, /) -> None:
            seen(self, context, "tag")

    class Mixin:
        def model_post_init(self, context: Any, /) -> None:
            seen(self, context, "role")

    class Mixed(Mixin, Message):
        pass

    class Hook(HookResult):
        def model_post_init(self, context: Any, /) -> None:
            seen(self, context, "action")

    class Ledger(AttemptLedger):
        def model_post_init(self, context: Any, /) -> None:
            super().model_post_init(context)
            EVENTS.append(("ledger private", repr(getattr(self, "_declared_order", "missing"))))
            seen(self, context, "run_id")

    class Constants(LoopConstants):
        def model_post_init(self, context: Any, /) -> None:
            seen(self, context, "max_turns_per_run")

    class Silent(Message):
        pass

    message = {"role": "user", "content": "hi"}
    return {
        "Plain": (Plain, message), "Deeper": (Deeper, message), "WithField": (WithField, message),
        "Validated": (Validated, message), "Mixed": (Mixed, message), "Hook": (Hook, {"action": "allow"}),
        "Ledger": (Ledger, {"run_id": "r"}), "Constants": (Constants, {}), "Silent": (Silent, message),
    }


def ask() -> dict:
    out: dict = {}
    for label, (cls, data) in _classes().items():
        text = json.dumps(data)
        strings = {key: str(value) for key, value in data.items()}
        out[f"{label} init"] = call(lambda: cls(**data))
        out[f"{label} model_validate"] = call(lambda: cls.model_validate(data))
        out[f"{label} model_validate context"] = call(lambda: cls.model_validate(data, context={"k": 1}))
        out[f"{label} model_validate_json"] = call(lambda: cls.model_validate_json(text))
        out[f"{label} model_validate_json context"] = call(lambda: cls.model_validate_json(text, context={"k": 2}))
        out[f"{label} model_validate_strings context"] = call(
            lambda: cls.model_validate_strings(strings, context={"k": 3}))
        out[f"{label} model_construct"] = call(lambda: cls.model_construct(**data))
        out[f"{label} model_construct fields set"] = call(lambda: cls.model_construct(_fields_set=set(), **data))
        made = cls(**data)
        out[f"{label} model_validate instance"] = call(lambda: cls.model_validate(made, context={"k": 4}))
        out[f"{label} model_copy"] = call(lambda: made.model_copy())
        out[f"{label} model_copy update"] = call(lambda: made.model_copy(update={}))
        out[f"{label} copy"] = call(lambda: copy.copy(made))
        out[f"{label} deepcopy"] = call(lambda: copy.deepcopy(made))
        out[f"{label} pickle"] = call(lambda: pickle.loads(pickle.dumps(made)))
    return out


if __name__ == "__main__":
    # Made once, and bound in the module under their names, where pickle
    # finds a class by its qualified name.
    _classes_made = _classes()
    for _label, (_cls, _) in _classes_made.items():
        _cls.__qualname__ = _label
        _cls.__module__ = "__main__"
        globals()[_label] = _cls
    _classes = lambda: _classes_made  # noqa: E731 - the same classes for every question
    print(json.dumps(ask(), sort_keys=True))
