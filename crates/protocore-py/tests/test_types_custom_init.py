# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A subclass with its own ``__init__``: its body runs first, ``super().__init__(**data)`` validates and calls ``model_post_init``, as the pin does.

``test_types_custom_init_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

import pytest

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_custom_init_probe.py")
# The text of the error an instance not initialised yet gives names its type as the interpreter does
# (`__name__` up to 3.12, `module.qualname` from 3.13): the pin is asked on the wheel's own interpreter.
answers = fixture_of(PROBE, same_interpreter=True)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_body_of_the_init_runs_before_the_input_is_validated(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for name in ("Plain refused", "NoPost refused", "Deeper refused", "ViaMixin refused", "Fails() refused"):
        assert pin[name]["events"] and wheel[name]["events"] == pin[name]["events"], name
        assert pin[name]["events"][0][:2] == ["init", "start"] or pin[name]["events"][0] == ["mixin init"], name
    assert pin["Checked()"]["events"][0] == ["init", "start"] == wheel["Checked()"]["events"][0]
    assert pin["Raises()"]["raised"] == wheel["Raises()"]["raised"] == "RuntimeError"


def test_positional_arguments_and_changed_keywords_reach_the_validation(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for name in ("Positional('x', 'y')", "Renamed(who=)", "Renamed()",
                 "Renamed model_validate", "Renamed model_validate_json", "Reshaped(name=)",
                 "Reshaped model_validate"):
        assert "raised" not in pin[name] and wheel[name] == pin[name], name
    assert pin["Renamed(role=) refused"]["raised"] == wheel["Renamed(role=) refused"]["raised"] == "ValidationError"
    assert ["tag validator", "n"] in wheel["Reshaped(name=)"]["events"]


def test_an_instance_not_initialised_yet_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for name in ("Early()", "Early model_validate", "Early dump"):
        assert wheel[name] == pin[name], name
    reads = {tuple(e[:3]) for e in pin["Early()"]["events"] if e[0] == "early" and e[1] != "class"}
    assert ("early", "role", "AttributeError") in reads and ("early", "model_fields_set", "AttributeError") in reads


def test_the_probe_sees_the_pins_order(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert [e[:2] for e in pin["Plain()"]["events"]] == [["init", "start"], ["post_init", None], ["init", "end"]]
    assert pin["Plain model_validate"]["events"] == pin["Plain()"]["events"]
    assert pin["group()"]["events"] and pin["group model_construct"]["events"]
    assert "b" in str(pin["info b raises"]["events"]) and "('b', 'b')" not in str(pin["info b raises"]["events"])


def test_a_subclass_with_its_own_init_has_the_native_init_to_call() -> None:
    from protocore.contracts.types import Message

    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)

    made = Mine(role="user", content="x")
    assert made.role.value == "user"
    assert isinstance(made, Message)
    # The bases of the class are the ones its statement names, as on the pin.
    assert Mine.__bases__ == (Message,) and Mine.__base__ is Message
    assert Mine.__mro__[:2] == (Mine, Message)
    assert Mine in Message.__subclasses__()


def test_the_class_shape_and_the_intermediate_base_are_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for name in ("class shape", "intermediate base: OverBase()", "intermediate base: OverOver()",
                 "intermediate base: OverBase model_validate", "nested in place", "nested in place model_validate",
                 "reordered", "Message()", "Message() positional"):
        assert wheel[name] == pin[name], name
    assert pin["intermediate base: OverBase()"]["class"] == "OverBase"
    assert "in place" in str(pin["nested in place"]["events"]) and "changed" in str(pin["nested in place"]["events"])


def test_an_init_that_never_calls_super_init_is_refused_loudly() -> None:
    from protocore._rs import UnbuiltError
    from protocore.contracts.types import Message

    class Silent(Message):
        def __init__(self, **data):
            pass

    with pytest.raises(UnbuiltError, match="without calling super"):
        Silent(role="user")


def test_initialising_a_built_instance_again_with_other_values_is_refused_loudly() -> None:
    from protocore._rs import UnbuiltError
    from protocore.contracts.types import Message

    class Twice(Message):
        def __init__(self, **data):
            super().__init__(**data)
            super().__init__(**{**data, "role": "assistant"})

    with pytest.raises(UnbuiltError, match="again with other values"):
        Twice(role="user")


def test_the_init_of_a_class_keeps_its_signature_and_name() -> None:
    import inspect

    from protocore.contracts.types import Message

    class Named(Message):
        def __init__(self, text, *, flag=False, **data):
            """Mine."""
            super().__init__(**data)

    assert inspect.signature(Named.__init__) == inspect.signature(Named.__init__.__wrapped__)
    assert Named.__init__.__name__ == "__init__" and Named.__init__.__doc__ == "Mine."
    assert Named("x", flag=True, role="user").role.value == "user"
