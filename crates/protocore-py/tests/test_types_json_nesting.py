# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``model_validate_json`` refuses a text nested past what the reference reads as the reference does.

The reference reads a text with ``pydantic_core.from_json``, which stops at 200 levels with
``json_invalid``. The wheel's readers (serde, which stops at 128, and the interpreter's) did not
know the limit: an array nested past 200 was an array, so a ``model_type`` refusal, or a document.
``test_types_json_nesting_probe.py`` asks every model of the package, ``ConstantGroup`` included,
every shape of document, as ``str``, ``bytes`` and ``bytearray``, of the pinned checkout and of the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_json_nesting_probe.py")
answers = fixture_of(PROBE)

MESSAGE = "protocore.contracts.types.Message"
GROUP = "protocore.contracts.config.ConstantGroup"


def test_every_model_refuses_a_deep_text_as_the_pin_does(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, f"{len(gone)} of {len(pin)}: " + json.dumps(dict(list(gone.items())[:4]), indent=1)[:6000]


def test_the_probe_asks_what_it_is_for(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert len(pin) > 5000
    for owner in (MESSAGE, GROUP, "subclass Plain", "subclass Fields"):
        stem = f"{owner} "
        # The reference's reader reads 200 levels and refuses what is past them, whatever the document is.
        for form in ("str", "bytes"):
            refused = pin[f"{stem}array 250 {form}"]
            assert refused["lines"][0]["type"] == "json_invalid", (owner, form, refused)
            assert "recursion limit exceeded" in refused["lines"][0]["ctx"]["error"]
            assert pin[f"{stem}array 100000 {form}"]["lines"][0]["type"] == "json_invalid"
            assert pin[f"{stem}array 990 {form}"]["lines"][0]["type"] == "json_invalid"
            assert pin[f"{stem}object 250 {form}"]["lines"][0]["type"] == "json_invalid"
            # ... and reads what is within them, an array being no object.
            assert pin[f"{stem}array 150 {form}"]["lines"][0]["type"] == "model_type", (owner, form)
        assert pin[f"{stem}array 250 with a wide integer str"]["lines"][0]["type"] == "json_invalid"
        assert pin[f"{stem}string of brackets str"]["lines"][0]["type"] == "model_type"


def test_a_message_text_nested_past_the_limit_is_json_invalid_not_model_type() -> None:
    """The case the probe was made for, asked of the wheel alone: no pin is needed to know the answer."""
    import pydantic

    from protocore.contracts.types import Message

    for depth in (129, 150, 200, 201, 202, 250, 990, 1500, 100000):
        try:
            Message.model_validate_json("[" * depth + "]" * depth)
        except pydantic.ValidationError as error:
            kind = error.errors()[0]["type"]
        assert kind == ("model_type" if depth <= 201 else "json_invalid"), (depth, kind)
