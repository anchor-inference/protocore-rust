# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the body of a subclass's ``__init__`` does with ``self`` is the pin's once ``super().__init__()`` has built it.

``self`` of such a body is a stand-in until ``super().__init__()`` (a native
model is built whole by that call); the call hands the built instance to the
body, so ``type(self)``, ``weakref``, ``object.__setattr__``, ``copy`` and
``pickle`` are done on the instance the constructor returns.
``test_types_custom_init_identity_probe.py`` asks the same questions of the
pinned checkout, on the reference interpreter, and of the wheel.

What differs is before the call, and is stated here (deviation 25).
"""
from __future__ import annotations

import gc
import json
import sys
import weakref
from pathlib import Path

import pytest

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_custom_init_identity_probe.py")
answers = fixture_of(PROBE)

#: The answers a stand-in gives before ``super().__init__()``, which are not the pin's:
#: the class of ``self`` is the stand-in's, which answers as the class does but is not it,
#: and no weak reference can be taken to an object that is not made yet.
BEFORE_THE_CALL = {"type is class", "weakref"}
#: What a reference taken before the call holds: the stand-in, which forwards but is not the instance.
KEPT_BEFORE_THE_CALL = {"Before: made is self"}
#: A built instance is not filled in twice, so the pin's re-validation of other values is refused loudly.
DROPPED_BY_NATIVE_MODELS = {"__init__ by hand, other values"}
#: Two writes of one name, through ``self`` and through a kept reference: the pin's later one stands, here the kept one.
CLASHES = {"Clash, kept first", "Clash, self first"}


def test_every_answer_after_the_call_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    after = {k: v for k, v in differ(pin, wheel).items()
             if k not in ("answers", *KEPT_BEFORE_THE_CALL, *DROPPED_BY_NATIVE_MODELS, *CLASHES)}
    inside = {name: differ(pin["answers"][name], wheel["answers"][name])
              for name in pin["answers"] if name not in ("Before", "Before after")}
    inside = {name: {k: v for k, v in gone.items() if k != "object.__setattr__"}
              for name, gone in inside.items()}
    inside = {name: gone for name, gone in inside.items() if gone}
    assert not after and not inside, json.dumps({"outside": after, "inside": inside}, indent=1)[:9000]


@pytest.mark.skipif(sys.version_info >= (3, 13), reason="CPython 3.13 lets object.__setattr__ act on a native class's instance")
def test_object_setattr_on_a_native_model_is_refused_up_to_3_12(answers: tuple[dict, dict]) -> None:
    """Any instance of a native model, one built by a constructor of the class as well:
    the interpreter refuses ``object.__setattr__`` where a class has a ``__setattr__`` of its own in C."""
    pin, wheel = answers
    assert pin["answers"]["After"]["object.__setattr__"] == [7, 7]
    assert "TypeError" in wheel["answers"]["After"]["object.__setattr__"]


@pytest.mark.skipif(sys.version_info < (3, 13), reason="up to 3.12 object.__setattr__ is refused on a native instance")
def test_object_setattr_on_the_built_instance_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert pin["answers"]["After"]["object.__setattr__"] == wheel["answers"]["After"]["object.__setattr__"] == [7, 7]


def test_self_after_the_call_is_the_object_the_constructor_returns(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for name in ("After", "ViaMixin", "Helped", "Closure"):
        assert pin[f"{name}: made is self"] is True and wheel[f"{name}: made is self"] is True, name
    assert wheel["answers"]["After"]["type is class"] is True
    # After the call `self` is the instance, whatever the body held before it: the reference
    # stored before the call is the stand-in, which is not.
    assert pin["Before: made is self"] is True and wheel["Before: made is self"] is False
    assert pin["answers"]["Before after"] == {"self is the stored": True, "type is class": True, "weakref": True}
    assert wheel["answers"]["Before after"] == {"self is the stored": False, "type is class": True, "weakref": True}
    assert wheel["answers"]["Helped helper"] == pin["answers"]["Helped helper"]


def test_a_reference_made_before_the_call_is_the_instance_in_the_frames_of_the_call(
        answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    expected = {"closure is self": True, "closure type": True, "alias is self": True}
    assert pin["answers"]["Closure"] == wheel["answers"]["Closure"] == expected


def test_the_body_is_given_the_instance_whatever_the_depth_of_the_call(answers: tuple[dict, dict]) -> None:
    """``super().__init__()`` far below the body (300 frames of a helper that holds ``self``): every
    frame on the way, the body's included, has the instance after it. The frames were looked for up to a
    depth of 64, and none was given the instance below that."""
    pin, wheel = answers
    expected = {"levels": 301, "type is class at every level": True}
    assert pin["answers"]["Deep"] == wheel["answers"]["Deep"] == expected
    assert wheel["answers"]["Deep after"]["type is class"] is True


def test_the_body_is_given_the_instance_when_another_thread_makes_the_call(answers: tuple[dict, dict]) -> None:
    """The body starts a thread that calls ``super().__init__()`` and waits for it: the frames of the thread
    that waits (a plain local ``self``, not a cell) and the thread's own have the instance. The frames
    were those of the calling thread's stack up to the body, which are not there."""
    pin, wheel = answers
    for name in ("ThreadedArgument", "ThreadedClosure"):
        assert pin["answers"][name]["in the thread"] is True and wheel["answers"][name]["in the thread"] is True, name
        assert pin["answers"][name]["in the body"] is True and wheel["answers"][name]["in the body"] is True, name
        assert wheel["answers"][f"{name} after"]["type is class"] is True, name


def test_a_write_through_a_kept_reference_reaches_the_instance(answers: tuple[dict, dict]) -> None:
    """``object.__setattr__`` on a reference to ``self`` kept from before the call, in the body after the call
    and after the constructor returned: the pin has one object, so the write is the instance's. The stand-in
    had a dictionary of its own, and the write was lost (the instance did not have it, ``vars()`` was another
    dictionary)."""
    pin, wheel = answers
    expected = {
        "written in the body": 1, "written after the constructor": 2, "seen through the reference": [1, 2],
        "vars of the reference": ["_after_the_constructor", "_in_the_body"], "same dictionary": True,
        "field through the reference": "user",
    }
    assert pin["Aliased"] == wheel["Aliased"] == expected


def test_a_write_through_a_kept_reference_in_the_body_is_seen_by_self_when_the_body_returns() -> None:
    """What is not the pin's, stated: between the call and the end of the body, ``object.__setattr__`` on a
    kept reference puts the name where only that reference reads it (``self`` is the instance, which gets it
    when the body returns), so ``self`` has it not yet there, and says so loudly (``AttributeError``)."""
    from protocore.contracts.types import Message

    kept: list = []
    seen: dict = {}

    class Writes(Message):
        def __init__(self, **data):
            kept.append(self)
            super().__init__(**data)
            object.__setattr__(kept[0], "_note", 1)
            seen["through the reference"] = kept[0]._note
            try:
                seen["through self"] = self._note
            except AttributeError:
                seen["through self"] = "AttributeError"

    made = Writes(role="user")
    assert seen == {"through the reference": 1, "through self": "AttributeError"}
    assert made._note == 1


def test_what_is_put_on_self_before_the_call_with_object_setattr_is_dropped_by_it(
        answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert pin["answers"]["PreAttribute"] == wheel["answers"]["PreAttribute"] == {"dropped by the call": "missing"}


def test_the_stand_in_before_the_call_is_the_pins_but_for_the_two_stated_answers(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    before_pin, before_wheel = pin["answers"]["Before"], wheel["answers"]["Before"]
    gone = differ(before_pin, before_wheel)
    assert set(gone) == BEFORE_THE_CALL, gone
    assert before_pin["type is class"] is True and before_wheel["type is class"] is False
    assert before_pin["weakref"] is True and "TypeError" in before_wheel["weakref"]
    # Everything else the body asks: the class's name, fields and checks, the instance's dictionary,
    # what object.__setattr__ puts there, a field not set yet.
    assert before_wheel["type == class"] is True
    assert before_wheel["__dict__"] == {} and before_wheel["a field"] == "AttributeError"
    assert before_wheel["object.__setattr__"] == [5, 5, {"_pre": 5}]


def test_initialising_a_built_instance_again_by_hand_takes_the_same_values_only(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert pin["__init__ by hand, the same values"] == wheel["__init__ by hand, the same values"] == "ok"
    assert pin["answers"]["Twice"] == wheel["answers"]["Twice"]
    # The pin validates the other values into the same object; the built one is not filled in twice.
    assert pin["__init__ by hand, other values"] == ["ok", "assistant"]
    assert wheel["__init__ by hand, other values"] == "UnbuiltError"


def test_a_reference_kept_from_before_the_call_forwards_to_the_instance() -> None:
    from protocore.contracts.types import Message

    kept: list = []

    class Keeps(Message):
        def __init__(self, **data):
            kept.append(self)
            super().__init__(**data)

    made = Keeps(role="user", content="x")
    stand_in = kept[0]
    assert stand_in == made and stand_in.role == made.role and isinstance(stand_in, Keeps)
    assert stand_in.model_dump() == made.model_dump()
    assert repr(stand_in) == repr(made)
    stand_in._note = 1
    assert made._note == 1


def test_the_stand_in_copies_and_pickles_as_the_instance_does() -> None:
    import copy

    from protocore.contracts.types import Message

    kept: list = []

    class Keeps(Message):
        def __init__(self, **data):
            kept.append(self)
            super().__init__(**data)

    made = Keeps(role="user", content="x")
    assert copy.copy(kept[0]) == made and type(copy.copy(kept[0])) is Keeps
    assert copy.deepcopy(kept[0]) == made
    assert kept[0].__reduce_ex__(2)[1:] == made.__reduce_ex__(2)[1:]


def test_a_stand_in_not_built_yet_refuses_a_copy() -> None:
    import copy

    from protocore.contracts.types import Message

    seen: list = []

    class Early(Message):
        def __init__(self, **data):
            try:
                copy.copy(self)
            except TypeError as error:
                seen.append(str(error))
            super().__init__(**data)

    Early(role="user")
    assert seen and "not initialised" in seen[0]


def test_a_class_with_its_own_init_is_freed_with_its_instances_as_the_pins_is() -> None:
    """Nothing the module keeps holds the class: a class made in a function, with its
    instances and its stand-in, is gone after the references to it are."""
    from protocore.contracts.types import Message

    def make() -> tuple:
        class Temp(Message):
            tag: str = "t"

            def __init__(self, **data):
                super().__init__(**data)

        made = Temp(role="user", tag="x")
        made2 = Temp.model_validate({"role": "user"})
        return weakref.ref(Temp), weakref.ref(made), weakref.ref(made2)

    refs = make()
    gc.collect()
    assert [ref() for ref in refs] == [None, None, None]


def test_the_body_is_given_the_instance_when_the_call_is_made_from_the_body_of_another_construction(
        answers: tuple[dict, dict]) -> None:
    """``super(Outer, self).__init__()`` called from the body of an ``Inner`` that ``Outer``'s body constructs:
    the nearest ``_initialise`` on the stack is the inner one's, and the frames of ``Outer``'s body, which
    are above it, were left with the stand-in, with no word of it."""
    pin, wheel = answers
    expected = {"type is class after the inner construction": True}
    assert pin["answers"]["Outer"] == wheel["answers"]["Outer"] == expected
    assert wheel["answers"]["Outer after"]["type is class"] is True


def test_the_later_of_two_writes_of_a_name_through_self_and_a_kept_reference_is_not_told_and_said_so(
        answers: tuple[dict, dict]) -> None:
    """The pin has one object, so the write made later stands. The stand-in's own dictionary and the
    instance's say nothing of when a write was made, so what was written through the kept reference is given
    to the instance when the body returns, and stands whatever the order was: the pin's answer where it was
    the later one, and a ``RuntimeWarning`` naming the name where it was not (and where it was, as the
    order is not known)."""
    pin, wheel = answers
    assert pin["Clash, kept first"] == [2, []] and pin["Clash, self first"] == [1, []]
    assert wheel["Clash, self first"] == [1, ["RuntimeWarning"]]
    assert wheel["Clash, kept first"] == [1, ["RuntimeWarning"]]
