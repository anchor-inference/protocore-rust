# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A value nested deep in a field of a model: every way of using the model answers as the pin does, or refuses loudly.

``test_types_nesting_limits_probe.py`` builds a value of 1 to 1000 nested containers in twelve fields,
and in a snapshot's history, of the pinned checkout and of the wheel, and asks the constructor,
``model_validate``, ``model_validate_json``, both dumps, both copies, ``==``, ``repr`` and the round trips.

Where the reference holds a value and the wheel cannot (an ``Any`` the model keeps as a document, not as the
caller's own object, nested past 255 levels, which the reference's JSON writer refuses to write) the wheel
refuses it at construction with a ``ValidationError`` naming the limit; those cases are compared up to the
depth the wheel holds and refused above it (``HELD_TO``, ``docs/native.md``, deviation 26).
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

from pin_compare import fixture_of

# The pin's snapshot of a deep history fails there before anything is compared.
pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="pydantic-core guards the depth of a serialization with a lower "
                                "limit on Windows, for the pin's models too")

PROBE = Path(__file__).with_name("test_types_nesting_limits_probe.py")
answers = fixture_of(PROBE)

#: The first depth at which a field the model holds as a document is refused at construction (a value of
#: ``depth`` nested containers), by the field.
REFUSED_FROM = {
    "Message.reasoning_items": 254,
    "Message.unknown key": 255,
    "Session.metadata": 255,
    "SubagentResult.metadata": 255,
    "ToolParameterSchema.properties": 255,
    "ToolResult.metadata": 255,
}
#: How a version of ``pydantic_core`` says that its serializer went past 255 levels.
WORDS_OF_THE_DEPTH_LIMIT = ("Circular reference detected (depth exceeded)", "Maximum serialization depth exceeded")
REFUSAL = "ValidationError: 1x value_error Value error, nested deeper than 256 levels — gave up at P"


def split(key: str) -> tuple[str, str, int, str]:
    name, kind, depth, op = key.rsplit(" ", 3)
    return name, kind, int(depth), op


def refused(key: str) -> bool:
    if key.startswith("snapshot"):
        return False
    name, _, depth, _ = split(key)
    return name in REFUSED_FROM and depth >= REFUSED_FROM[name]


def test_every_use_of_a_deep_value_answers_as_the_pin_does(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    # A case the model was not built for has no operations after the constructor.
    assert set(wheel) <= set(pin) and all(refused(k) for k in set(pin) - set(wheel)), sorted(set(pin) ^ set(wheel))[:10]
    gone = {k: (pin[k], wheel[k]) for k in pin if not refused(k) and pin[k] != wheel[k]}
    assert not gone, f"{len(gone)} of {len(pin)}: " + json.dumps(dict(list(gone.items())[:6]), indent=1)[:6000]


def test_a_value_the_wheel_cannot_hold_is_refused_loudly_where_the_pin_holds_it(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    asked = [k for k in pin if refused(k) and split(k)[3] == "ctor"]
    assert len(asked) >= 6 * 2 * 4
    for key in asked:
        assert pin[key] == "ok", key
        assert wheel[key].startswith(REFUSAL), (key, wheel[key])
    # ... and the depth before it is held, and read back as the pin reads it (the test above compares).
    for name in REFUSED_FROM:
        assert wheel[f"{name} d 253 ctor"] == "ok", name


def test_the_limits_the_pin_states_are_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    # A validator of the reference refuses a field nested past 200 levels, by name, and its writer past 255.
    for name in ("Message.metadata", "ToolResultBlock.metadata", "ToolResult.ui_payload", "Event.payload"):
        for kind in ("d", "l"):
            assert pin[f"{name} {kind} 200 ctor"] == "ok" == wheel[f"{name} {kind} 200 ctor"], name
            assert pin[f"{name} {kind} 201 ctor"].startswith("ValidationError: 1x value_error Value error, "), name
            assert pin[f"{name} {kind} 201 ctor"] == wheel[f"{name} {kind} 201 ctor"], name
    # The text of the refusal is ``pydantic_core``'s, which words the depth limit of its serializer by its version
    # (2.46.4 says ``Circular reference detected (depth exceeded)``, 2.50.5 ``Maximum serialization depth exceeded``): the
    # wheel calls that library, so the words are whatever the pin's interpreter reads out of it, and the same for every field.
    refusal = pin["ToolCall.arguments d 256 dump_json"]
    assert refusal.startswith("PydanticSerializationError: Error serializing to JSON: ValueError: "), refusal
    assert refusal.endswith(WORDS_OF_THE_DEPTH_LIMIT), refusal
    for name in ("ToolCall.arguments", "Session.metadata", "ToolResult.metadata"):
        assert pin[f"{name} d 255 dump_json"] == "ok"
        assert pin[f"{name} d 256 dump_json"] == refusal, name
    for name in ("ToolCall.arguments",):
        for depth in (256, 257, 300, 400, 1000):
            assert wheel[f"{name} d {depth} dump_json"] == pin[f"{name} d {depth} dump_json"] == refusal, depth
            assert wheel[f"{name} d {depth} ctor"] == "ok"
    # A text the reference's reader refuses, past 200 levels, is refused before any model reads it.
    assert pin["Message.metadata d 200 validate_json"].startswith("ValidationError: 1x json_invalid")
    assert wheel["Message.metadata d 199 validate_json"] == "ok"
    # The deep ``arguments_json`` is a text, which the reference does not read as JSON.
    assert pin["ToolUseBlock.arguments_json d 1000 ctor"] == wheel["ToolUseBlock.arguments_json d 1000 ctor"]


def test_a_snapshot_with_a_deep_history_is_resumed_and_written_as_the_pin_does(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    keys = [k for k in pin if k.startswith("snapshot")]
    assert len(keys) == 33
    gone = {k: (pin[k], wheel[k]) for k in keys if pin[k] != wheel[k]}
    assert not gone, json.dumps(gone, indent=1)[:5000]
    assert pin["snapshot history metadata 200"]["ok"] is True and pin["snapshot history metadata 200"]["metadata depth"] == 200
    assert pin["snapshot history metadata 201"].startswith("ValidationError")
