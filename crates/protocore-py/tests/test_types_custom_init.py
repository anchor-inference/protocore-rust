# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A subclass with its own ``__init__`` calls ``model_post_init`` inside ``super().__init__()``, as the pin does.

``test_types_custom_init_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

import pytest

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_custom_init_probe.py")
answers = fixture_of(PROBE)


#: What differs from the pin, and how (docs/native.md, "Deviations accepted"): the
#: constructor builds the instance - the fields' validators run - before the
#: class's ``__init__`` runs, so the ``__init__`` of a class whose input is
#: refused never starts, and the validators of a class with its own ``__init__``
#: run before its ``__init__`` body, not inside ``super().__init__()``.
REFUSED = {f"{label} refused" for label in ("Plain", "NoPost", "Deeper", "ViaMixin")}
VALIDATORS = {"Checked()", "Checked model_validate"}


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = {k: v for k, v in differ(pin, wheel).items() if k not in REFUSED | VALIDATORS}
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_a_refused_input_is_the_same_error_without_the_init_having_started(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for name in REFUSED:
        assert {k: v for k, v in pin[name].items() if k != "events"} == \
            {k: v for k, v in wheel[name].items() if k != "events"}, name
        assert wheel[name]["events"] == [] and pin[name]["events"], name


def test_the_validators_of_a_class_with_its_own_init_run_before_its_init_body(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for name in VALIDATORS:
        assert pin[name]["events"][0] == ["init", "start"], name
        assert wheel[name]["events"][-1] != ["init", "start"], name
        assert pin[name]["class"] == wheel[name]["class"] == "Checked"
        assert ["post_init", None] in wheel[name]["events"] and ["init", "end"] in wheel[name]["events"]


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
    assert Mine.__mro__[0] is Mine and Message in Mine.__mro__


def test_keywords_the_init_changes_are_refused_loudly_not_passed_over() -> None:
    from protocore._rs import UnbuiltError
    from protocore.contracts.types import Message

    class Changing(Message):
        def __init__(self, **data):
            data["content"] = "other"
            super().__init__(**data)

    with pytest.raises(UnbuiltError, match="other keywords than the call gave"):
        Changing(role="user", content="x")

    class Positional(Message):
        def __init__(self, text, **data):
            super().__init__(content=text, **data)

    with pytest.raises(UnbuiltError, match="positional arguments"):
        Positional("x", role="user")
