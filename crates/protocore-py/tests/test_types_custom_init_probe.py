# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A subclass with an ``__init__`` of its own, ``model_post_init``, ``ValidationInfo.data`` and ``ConstantGroup``: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_custom_init.py`` runs it on the reference
interpreter and on the wheel and compares.

Each class records what happens in its ``__init__``, ``model_post_init`` and
validators in order, so an answer says where Pydantic calls each: the
constructor runs ``__init__`` first and ``model_post_init`` is called inside
``super().__init__``; ``model_validate`` and ``model_validate_json`` call the
class's ``__init__`` with the input.
"""
from __future__ import annotations

import json
import re
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

EVENTS: list[Any] = []


def norm(value: Any) -> Any:
    text = repr(value) if not isinstance(value, (str, int, float, bool, type(None))) else value
    if isinstance(text, str):
        text = re.sub(r"datetime\.datetime\([^)]*\)\)?", "DT", text)
        text = re.sub(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "UUID", text)
    return text


def call(read: Callable[[], Any]) -> dict:
    EVENTS.clear()
    try:
        made = read()
        answer: dict = {"class": type(made).__name__}
    except Exception as error:  # noqa: BLE001 - the answer is the error
        answer = {"raised": type(error).__name__, "message": str(error).split("\n")[0][:240]}
    answer["events"] = [norm(e) if not isinstance(e, (list, tuple)) else [norm(x) for x in e] for e in EVENTS]
    return answer


def main() -> dict:
    from pydantic import ValidationInfo, field_validator, model_validator

    from protocore.contracts.types import Message, TextBlock

    out: dict = {}
    base = {"role": "user", "content": "x"}

    class Plain(Message):
        def __init__(self, **data):
            EVENTS.append(("init", "start"))
            super().__init__(**data)
            EVENTS.append(("init", "end", self.role))

        def model_post_init(self, context, /):
            EVENTS.append(("post_init", context, self.role))

    class NoPost(Message):
        def __init__(self, **data):
            EVENTS.append(("init", "start"))
            super().__init__(**data)
            EVENTS.append(("init", "end"))

    class WithField(Message):
        tag: str = "t"

        def __init__(self, **data):
            EVENTS.append(("init", "start", sorted(data)))
            super().__init__(**data)
            EVENTS.append(("init", "end", self.tag))

        def model_post_init(self, context, /):
            EVENTS.append(("post_init", context, self.tag))

    class Deeper(Plain):
        pass

    class Mixin:
        def __init__(self, **data):
            EVENTS.append(("mixin init",))
            super().__init__(**data)

    class ViaMixin(Mixin, Message):
        def model_post_init(self, context, /):
            EVENTS.append(("post_init", context))

    class Checked(Message):
        tag: str = "t"

        def __init__(self, **data):
            EVENTS.append(("init", "start"))
            super().__init__(**data)
            EVENTS.append(("init", "end"))

        @field_validator("tag")
        @classmethod
        def _tag(cls, value):
            EVENTS.append(("field validator", value))
            return value

        @model_validator(mode="after")
        def _after(self):
            EVENTS.append(("model validator after",))
            return self

        def model_post_init(self, context, /):
            EVENTS.append(("post_init", context))

    class Twice(Message):
        def __init__(self, **data):
            super().__init__(**data)
            try:
                super().__init__(**data)
            except Exception as error:  # noqa: BLE001
                EVENTS.append(("second init", type(error).__name__))

    class Positional(Message):
        def __init__(self, text, *rest, **data):
            EVENTS.append(("init", text, rest))
            super().__init__(**data)
            EVENTS.append(("init", "end", self.role))

    class Renamed(Message):
        def __init__(self, **data):
            EVENTS.append(("init", "start", sorted(data)))
            data["role"] = data.pop("who", "user")
            super().__init__(**data)
            EVENTS.append(("init", "end", self.role))

    class Early(Message):
        tag: str = "t"

        def __init__(self, **data):
            for name in ("role", "tag", "model_fields_set", "created_at"):
                try:
                    EVENTS.append(("early", name, norm(getattr(self, name))))
                except AttributeError as error:
                    EVENTS.append(("early", name, type(error).__name__, str(error)))
            EVENTS.append(("early", "class", type(self).__name__ if False else self.__class__.__name__,
                           isinstance(self, Early), isinstance(self, Message)))
            super().__init__(**data)
            self._private = 5
            EVENTS.append(("late", self.role, self.tag, self._private, sorted(self.model_fields_set)))

    class Elsewhere(Early):
        pass

    Elsewhere.__module__ = "pkg.mod"

    class Reshaped(Message):
        tag: str = "t"

        def __init__(self, **data):
            super().__init__(**{"role": "assistant", "tag": data.get("name", "none")})

        @field_validator("tag")
        @classmethod
        def _tag(cls, value):
            EVENTS.append(("tag validator", value))
            return value

    class Fails(Message):
        def __init__(self, **data):
            EVENTS.append(("init", "start"))
            try:
                super().__init__(**data)
            except Exception as error:  # noqa: BLE001
                EVENTS.append(("init caught", type(error).__name__, error.error_count()))
                raise
            EVENTS.append(("init", "end"))

    class Raises(Message):
        def __init__(self, **data):
            raise RuntimeError("body")

    out["Positional('x', 'y')"] = call(lambda: Positional("x", "y", role="user"))
    out["Positional(role=)"] = call(lambda: Positional(role="user"))
    out["Positional model_validate"] = call(lambda: Positional.model_validate({"role": "user"}))
    out["Renamed(who=)"] = call(lambda: Renamed(who="assistant"))
    out["Renamed()"] = call(lambda: Renamed())
    out["Renamed(role=) refused"] = call(lambda: Renamed(who="nobody"))
    out["Renamed model_validate"] = call(lambda: Renamed.model_validate({"who": "assistant"}))
    out["Renamed model_validate_json"] = call(lambda: Renamed.model_validate_json('{"who": "assistant"}'))
    out["Early()"] = call(lambda: Early(role="user", tag="q"))
    out["Elsewhere()"] = call(lambda: Elsewhere(role="user", tag="q"))
    out["Elsewhere model_validate"] = call(lambda: Elsewhere.model_validate({"role": "user"}))
    out["Early model_validate"] = call(lambda: Early.model_validate({"role": "user"}))
    out["Reshaped(name=)"] = call(lambda: Reshaped(name="n"))
    out["Reshaped model_validate"] = call(lambda: Reshaped.model_validate({"name": "n"}))
    out["Fails() refused"] = call(lambda: Fails(role="nobody"))
    out["Fails() ok"] = call(lambda: Fails(role="user"))
    out["Raises()"] = call(lambda: Raises())
    out["Raises model_validate"] = call(lambda: Raises.model_validate({}))
    out["Early dump"] = call(lambda: (Early(role="user").model_dump(exclude={"created_at"}), Early(role="user") == Early(role="user")))

    class Base(Message):
        tag: str = "t"

    class OverBase(Base):
        def __init__(self, **data):
            EVENTS.append(("init", "start", sorted(data)))
            super().__init__(**data)
            EVENTS.append(("init", "end", self.tag))

        def model_post_init(self, context, /):
            EVENTS.append(("post_init", context, self.tag))

    class OverNoField(Base):
        pass

    class OverOver(OverNoField):
        def __init__(self, **data):
            super().__init__(**data)

    class Nested(Message):
        def __init__(self, **data):
            data["metadata"]["tag"] = "in place"
            data["content_blocks"][0]["text"] = "changed"
            super().__init__(**data)

    class Reorder(Message):
        def __init__(self, **data):
            data.pop("metadata", None)
            data["metadata"] = {"b": 1, "a": 2}
            super().__init__(**data)

    out["intermediate base: OverBase()"] = call(lambda: OverBase(role="user", tag="q"))
    out["intermediate base: OverBase model_validate"] = call(lambda: OverBase.model_validate({"role": "user"}))
    out["intermediate base: OverOver()"] = call(lambda: OverOver(role="user"))
    out["intermediate base: Base()"] = call(lambda: Base(role="user"))
    def seen(made):
        EVENTS.append(("seen", dict(made.metadata), made.content_blocks[0].text,
                       made.model_dump(exclude={"created_at"})["metadata"]))
        return made

    out["nested in place"] = call(lambda: seen(
        Nested(role="user", metadata={"x": 1}, content_blocks=[{"kind": "text", "text": "x"}])))
    out["nested in place model_validate"] = call(lambda: seen(
        Nested.model_validate({"role": "user", "metadata": {"x": 1}, "content_blocks": [{"kind": "text", "text": "x"}]})))
    out["reordered"] = call(lambda: EVENTS.append(("keys", list(Reorder(role="user", metadata={"z": 1}).metadata))) or Reorder(role="user"))
    out["class shape"] = {"value": [
        [c.__name__ for c in Plain.__bases__], Plain.__base__ is Message,
        [c.__name__ for c in Plain.__mro__ if c.__name__ != "BaseModel"],
        [c.__name__ for c in OverBase.__mro__ if c.__name__ != "BaseModel"], Plain in Message.__subclasses__(),
        Plain.__init__.__name__, Plain.__init__.__qualname__.rsplit(".", 1)[-1], OverBase in Base.__subclasses__(),
        Message.__init__.__name__]}
    out["Message()"] = call(lambda: Message(role="user"))
    out["Message() positional"] = call(lambda: Message("user"))

    for label, cls in (("Plain", Plain), ("NoPost", NoPost), ("Deeper", Deeper), ("ViaMixin", ViaMixin)):
        out[f"{label}()"] = call(lambda cls=cls: cls(**base))
        out[f"{label} refused"] = call(lambda cls=cls: cls(role="nobody", content="x"))
        out[f"{label} model_validate"] = call(lambda cls=cls: cls.model_validate(base))
        out[f"{label} model_validate context"] = call(lambda cls=cls: cls.model_validate(base, context={"k": 1}))
        out[f"{label} model_validate_json"] = call(lambda cls=cls: cls.model_validate_json(json.dumps(base)))
        out[f"{label} model_validate an instance"] = call(lambda cls=cls: cls.model_validate(cls(**base)))
        out[f"{label} model_construct"] = call(lambda cls=cls: cls.model_construct(**base))
        out[f"{label} model_copy"] = call(lambda cls=cls: cls(**base).model_copy())
    out["WithField()"] = call(lambda: WithField(**base, tag="a"))
    out["WithField() default"] = call(lambda: WithField(**base))
    out["WithField model_validate"] = call(lambda: WithField.model_validate({**base, "tag": "a"}))
    out["Checked()"] = call(lambda: Checked(**base, tag="a"))
    out["Checked model_validate"] = call(lambda: Checked.model_validate({**base, "tag": "a"}))
    out["Twice()"] = call(lambda: Twice(**base))
    out["a field read after init"] = call(lambda: (Plain(**base).role, Plain(**base).model_dump(exclude={"created_at"})))

    # -- ValidationInfo.data: the fields that validated, in order
    seen: list = []

    def data_of(info: ValidationInfo) -> list:
        return sorted((k, repr(v)[:30] if k != "created_at" else "dt") for k, v in info.data.items())

    class Info(TextBlock):
        a: int = 1
        b: str = "b"
        c: list[int] = []

        @field_validator("a", mode="before")
        @classmethod
        def _a(cls, value, info: ValidationInfo):
            EVENTS.append(("a", data_of(info)))
            return value

        @field_validator("b")
        @classmethod
        def _b(cls, value, info: ValidationInfo):
            EVENTS.append(("b", data_of(info)))
            if value == "bad":
                raise ValueError("b is bad")
            return value

        @field_validator("c")
        @classmethod
        def _c(cls, value, info: ValidationInfo):
            EVENTS.append(("c", data_of(info)))
            return value

        @field_validator("text")
        @classmethod
        def _text(cls, value, info: ValidationInfo):
            EVENTS.append(("text", data_of(info)))
            return value

        @field_validator("a", "b", mode="wrap")
        @classmethod
        def _wrap(cls, value, handler, info: ValidationInfo):
            EVENTS.append(("wrap", info.field_name, data_of(info)))
            return handler(value)

    out["info ok"] = call(lambda: Info(text="t"))
    out["info all given"] = call(lambda: Info(text="t", a=2, b="x", c=[1]))
    out["info a refused by its type"] = call(lambda: Info(text="t", a="zz", b="x"))
    out["info b raises"] = call(lambda: Info(text="t", a=2, b="bad", c=[1]))
    out["info c refused by its type"] = call(lambda: Info(text="t", a=2, b="x", c=["z"]))
    out["info text refused by its type"] = call(lambda: Info(text=5, a=2, b="x"))
    out["info json"] = call(lambda: Info.model_validate_json('{"text":"t","a":2,"c":[3]}'))
    out["info model_validate"] = call(lambda: Info.model_validate({"text": "t", "a": "3"}, context={"x": 1}))

    # -- a subclass of the native ConstantGroup with a model_post_init
    from protocore.contracts.config import ConstantGroup

    class Group(ConstantGroup):
        def model_post_init(self, context, /):
            EVENTS.append(("post_init", context, self.key))

    given = {"key": "g", "owner": "o", "description": "d", "specs": (), "invariants": ()}
    out["group()"] = call(lambda: Group(**given))
    out["group refused"] = call(lambda: Group(**{**given, "key": 5}))
    out["group model_validate"] = call(lambda: Group.model_validate(given))
    out["group model_validate context"] = call(lambda: Group.model_validate(given, context={"k": 1}))
    out["group model_validate_json"] = call(lambda: Group.model_validate_json(json.dumps({**given, "specs": [], "invariants": []})))
    out["group model_construct"] = call(lambda: Group.model_construct(**given))
    out["group model_validate an instance"] = call(lambda: Group.model_validate(Group(**given)))
    out["group model_copy"] = call(lambda: Group(**given).model_copy())
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
