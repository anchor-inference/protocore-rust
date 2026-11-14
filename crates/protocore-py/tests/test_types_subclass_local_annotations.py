# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A subclass of a native model made in a function can name the function's types.

With ``from __future__ import annotations`` every annotation is a string.
Pydantic resolves it in the module's globals and the namespace of the frame
the ``class`` statement runs in, so ``Optional[Sub]`` finds a ``Sub`` local to
the function. A name defined only after the class is looked up again where
the model is first used, in the namespace of the frame that uses it; where it
cannot be found the model is not fully defined, which fails when the model is
used rather than when it is made.
"""
from __future__ import annotations

from typing import Optional

import pydantic
import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.tools.memory import RememberInput


def test_a_field_naming_a_local_type_is_resolved() -> None:
    class Sub(pydantic.BaseModel):
        n: int

    class WithLocal(RememberInput):
        extra: Optional[Sub] = None

    made = WithLocal(text="t", extra={"n": 1})
    assert isinstance(made.extra, Sub)
    assert made.model_dump()["extra"] == {"n": 1}


def test_a_refusal_of_a_local_typed_field_names_the_class() -> None:
    class Sub(pydantic.BaseModel):
        n: int

    class Titled(RememberInput):
        extra: Optional[Sub] = None

    with pytest.raises(pydantic.ValidationError) as caught:
        Titled(text="t", extra={"n": "x"})
    assert caught.value.title == "Titled"


def test_a_base_whose_init_subclass_is_python_still_finds_the_locals() -> None:
    class Sub(pydantic.BaseModel):
        n: int

    class Middle(RememberInput):
        def __init_subclass__(cls, **kwargs):
            super().__init_subclass__(**kwargs)

    class Leaf(Middle):
        extra: Optional[Sub] = None

    assert Leaf(text="t", extra={"n": 2}).extra == Sub(n=2)


def _early_without_its_type() -> type:
    class Early(RememberInput):
        later: Optional[Later] = None

    class Later(pydantic.BaseModel):
        n: int

    return Early


def test_a_name_defined_after_the_class_is_found_where_the_model_is_used() -> None:
    class Ahead(RememberInput):
        later: Optional[Later] = None

    class Later(pydantic.BaseModel):
        n: int

    assert Ahead(text="t", later={"n": 1}).later == Later(n=1)


def test_a_name_the_user_of_the_model_cannot_see_fails_when_the_model_is_used() -> None:
    early = _early_without_its_type()
    with pytest.raises(pydantic.PydanticUserError, match=r"`Early` is not fully defined"):
        early(text="t")


def test_a_loop_constants_subclass_finds_a_name_defined_after_it() -> None:
    class AheadConstants(LoopConstants):
        knob: Optional[Later] = None

    class Later(pydantic.BaseModel):
        level: int = 1

    assert AheadConstants(knob={"level": 2}).knob == Later(level=2)


def test_a_loop_constants_subclass_naming_a_local_type_is_resolved() -> None:
    class Knob(pydantic.BaseModel):
        level: int = 1

    class HostConstants(LoopConstants):
        knob: Optional[Knob] = None

    assert HostConstants(knob={"level": 3}).knob == Knob(level=3)
