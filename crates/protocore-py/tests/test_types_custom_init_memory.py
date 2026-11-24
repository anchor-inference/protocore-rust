# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A subclass with an ``__init__`` of its own costs the instance nothing beyond itself, and its class is freed.

The input of a constructor was held (deep-copied) for the whole life of every
instance of such a class, and the classes themselves were keys of tables of the
module, so a class made in a function (a factory, a test) was never freed. The pin
holds neither.
"""
from __future__ import annotations

import copy
import gc
import weakref
from typing import Any

import pytest
from pydantic import field_validator, model_validator

from protocore.contracts.types import Message

MARK = "a marker no other list of the process has"


def _lists_holding_the_marker() -> int:
    return sum(1 for item in gc.get_objects() if type(item) is list and item == [MARK])


def test_the_input_of_a_constructor_is_not_held_by_the_instance() -> None:
    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)

    gc.collect()
    payload = [MARK]
    made = [Mine(role="user", content="x", metadata={"k": payload}) for _ in range(5)]
    gc.collect()
    # The caller's list: a message holds its metadata as a value of the crate, not as Python lists.
    assert _lists_holding_the_marker() == 1, _lists_holding_the_marker()
    assert len(made) == 5


def test_the_input_of_a_constructor_is_not_copied(monkeypatch: pytest.MonkeyPatch) -> None:
    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)

    copies = []
    real = copy.deepcopy
    monkeypatch.setattr(copy, "deepcopy", lambda value, *args: copies.append(value) or real(value, *args))
    Mine(role="user", content="x", metadata={"k": [1, 2, 3]})
    Mine.model_validate({"role": "user", "metadata": {"k": [1, 2]}})
    assert copies == []


def _plain() -> type:
    class Plain(Message):
        def __init__(self, **data):
            super().__init__(**data)

    return Plain


def _with_fields() -> type:
    class Fields(Message):
        tag: str = "t"
        more: list[int] = [1]

        def __init__(self, **data):
            super().__init__(**data)

    return Fields


def _validated() -> type:
    class Checked(Message):
        tag: str = "t"

        def __init__(self, **data):
            super().__init__(**data)

        @field_validator("tag")
        @classmethod
        def _tag(cls, value: Any) -> Any:
            return value

        @model_validator(mode="after")
        def _after(self) -> Any:
            return self

        def model_post_init(self, context: Any, /) -> None:
            return None

    return Checked


def _deferred() -> type:
    class Deferred(Message):
        later: "NotDefinedYet | None" = None  # noqa: F821 - a name defined after the class

        def __init__(self, **data):
            super().__init__(**data)

    return Deferred


def _below_a_custom_init() -> type:
    class Top(Message):
        tag: str = "t"

        def __init__(self, **data):
            super().__init__(**data)

    class Below(Top):
        extra: int = 0

    return Below


def _not_custom() -> type:
    class Fields(Message):
        tag: str = "t"

        @field_validator("tag")
        @classmethod
        def _tag(cls, value: Any) -> Any:
            return value

    return Fields


@pytest.mark.parametrize("shape", [_plain, _with_fields, _validated, _deferred, _below_a_custom_init, _not_custom],
                         ids=lambda shape: shape.__name__.strip("_"))
def test_a_class_made_in_a_function_is_freed_with_its_instances(shape: Any) -> None:
    def make() -> list:
        kind = shape()
        refs = [weakref.ref(kind)]
        for build in (lambda: kind(role="user", content="x"), lambda: kind.model_validate({"role": "user"}),
                      lambda: kind.model_validate_json('{"role": "user"}'), lambda: kind.model_construct(role="user")):
            try:
                refs.append(weakref.ref(build()))
            except Exception:  # noqa: BLE001 - the deferred class refuses its input, and is freed all the same
                pass
        return refs

    refs = make()
    gc.collect()
    assert [ref() for ref in refs] == [None] * len(refs)
