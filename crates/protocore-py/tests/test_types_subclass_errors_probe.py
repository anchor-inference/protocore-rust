# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The errors of a subclass of a native model: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_subclass_errors.py`` runs it on the reference
interpreter and on the wheel and compares.

A subclass's validators, the native model's fields and the subclass's own
fields refuse an input in one ``ValidationError``: every line, in the order of
the fields, titled with the class, with ``default_factory_not_called`` for a
field omitted whose default factory takes the validated data after a line.
"""
from __future__ import annotations

import json
import re
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def norm(value: Any) -> Any:
    text = repr(value)
    text = re.sub(r"datetime\.datetime\([^)]*\)\)?", "DT", text)
    return re.sub(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "UUID", text)[:120]


def call(read: Callable[[], Any], events: list | None = None) -> dict:
    from pydantic import ValidationError

    if events is not None:
        events.clear()
    try:
        made = read()
        answer: dict = {"class": type(made).__name__}
        for name in ("d", "e"):
            if hasattr(made, name):
                answer[name] = getattr(made, name)
    except ValidationError as error:
        answer = {"raised": "ValidationError", "title": error.title, "count": error.error_count(),
                  "lines": [[line["type"], list(line["loc"]), line["msg"], norm(line["input"]),
                             norm(line.get("ctx", ""))] for line in error.errors(include_url=False)]}
    except Exception as error:  # noqa: BLE001 - the answer is the error
        answer = {"raised": type(error).__name__, "message": str(error).split("\n")[0][:200]}
    if events is not None:
        answer["events"] = [norm(e) for e in events]
    return answer


def main() -> dict:
    from pydantic import Field, ValidationInfo, field_validator, model_validator

    from protocore.contracts.types import Message, TextBlock

    out: dict = {}
    events: list = []

    class Info(TextBlock):
        a: int = 1
        b: str = "b"
        c: list[int] = []
        d: int = Field(default_factory=lambda data: len(data))
        e: int = Field(default_factory=lambda data: data["a"] + 100)

        @field_validator("b")
        @classmethod
        def _b(cls, value):
            if value == "bad":
                raise ValueError("b is bad")
            return value

        @field_validator("c", mode="before")
        @classmethod
        def _c(cls, value):
            if value == 9:
                raise AssertionError("c is nine")
            return value

    class Seen(TextBlock):
        a: int = 1
        b: str = "b"
        c: int = 3

        @field_validator("a", "b", "c")
        @classmethod
        def _all(cls, value, info: ValidationInfo):
            events.append((info.field_name, sorted(info.data)))
            if value in ("bad", -1):
                raise ValueError(f"{info.field_name} is bad")
            return value

        @model_validator(mode="after")
        def _model(self):
            events.append("model after")
            return self

    class Own(Message):
        tag: str = "t"
        n: int = 0

        @field_validator("tag")
        @classmethod
        def _tag(cls, value):
            if value == "bad":
                raise ValueError("tag is bad")
            return value

    class Plain(TextBlock):
        a: int = 1
        d: int = Field(default_factory=lambda data: len(data))

    class OnlyNative(TextBlock):
        @field_validator("text")
        @classmethod
        def _text(cls, value):
            if value == "bad":
                raise ValueError("text is bad")
            return value

    for label, make in (
        ("b bad + a refused", lambda: Info(text="t", a="zz", b="bad")),
        ("b bad + text refused", lambda: Info(text=5, b="bad")),
        ("text missing + b bad", lambda: Info(b="bad")),
        ("c nine + a refused", lambda: Info(text="t", a="zz", c=9)),
        ("c type refused + b bad", lambda: Info(text="t", b="bad", c=["z"])),
        ("a refused only", lambda: Info(text="t", a="zz")),
        ("text refused only", lambda: Info(text=5)),
        ("b bad only", lambda: Info(text="t", b="bad")),
        ("d given, b bad", lambda: Info(text="t", b="bad", d=1)),
        ("all given", lambda: Info(text="t", a=2, b="x", c=[1], d=7, e=8)),
        ("all omitted", lambda: Info(text="t")),
        ("a given", lambda: Info(text="t", a=5)),
        ("model_validate", lambda: Info.model_validate({"text": "t", "a": "q", "b": "bad"})),
        ("model_validate ok", lambda: Info.model_validate({"text": "t", "a": "3"})),
        ("model_validate_json", lambda: Info.model_validate_json('{"text":"t","a":"q","b":"bad"}')),
        ("model_validate_json ok", lambda: Info.model_validate_json('{"text":"t"}')),
        ("Plain a refused", lambda: Plain(text="t", a="x")),
        ("Plain text refused", lambda: Plain(text=5)),
        ("Plain ok", lambda: Plain(text="t")),
        ("OnlyNative bad", lambda: OnlyNative(text="bad")),
        ("OnlyNative refused + bad", lambda: OnlyNative(text=5)),
    ):
        out[label] = call(make)
    for label, make in (
        ("Seen ok", lambda: Seen()),
        ("Seen a bad", lambda: Seen(a=-1)),
        ("Seen a bad, b bad", lambda: Seen(a=-1, b="bad")),
        ("Seen a refused, b bad, c bad", lambda: Seen(a="x", b="bad", c=-1)),
        ("Seen b refused", lambda: Seen(b=5, c=-1)),
        ("Seen all bad", lambda: Seen(a=-1, b="bad", c=-1)),
    ):
        out[label] = call(make, events)
    for label, make in (
        ("Own tag bad + role refused", lambda: Own(role="nobody", tag="bad")),
        ("Own tag bad + n refused", lambda: Own(role="user", tag="bad", n="x")),
        ("Own n refused + role refused", lambda: Own(role="nobody", n="x")),
        ("Own ok", lambda: Own(role="user")),
    ):
        out[label] = call(make)
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
