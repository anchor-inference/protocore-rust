# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``model_validate_json`` reads ``str``, ``bytes`` and ``bytearray``, and refuses any other input as the pin does.

The wheel's took ``str`` only (a ``TypeError`` for the others), for every native model.
``test_types_validate_json_input_probe.py`` asks every model of the package, with
every kind of input and a few documents, of the pinned checkout and of the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

import pytest

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_validate_json_input_probe.py")
answers = fixture_of(PROBE)


def test_every_model_reads_every_kind_of_input_as_the_pins_does(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, f"{len(gone)} of {len(pin)}: " + json.dumps(dict(list(gone.items())[:6]), indent=1)[:6000]


def test_a_document_nested_deeper_than_the_reference_reads_is_refused_as_it_refuses_it(answers: tuple[dict, dict]) -> None:
    """A subclass with an ``__init__`` of its own (or with fields) read the text with ``json.loads``: a
    ``RecursionError`` for a text nested to the interpreter's limit and far beyond, a document read where
    the reference's reader stops at a depth of 200 (``json_invalid``, 'recursion limit exceeded')."""
    pin, wheel = answers
    deep = {key: pin[key] for key in pin if key.startswith("deep ")}
    assert len(deep) == 4 * (2 + 8 + 6 * 2) * 2 + 3
    gone = differ(deep, {key: wheel[key] for key in deep})
    assert not gone, f"{len(gone)} of {len(deep)}: " + json.dumps(dict(list(gone.items())[:4]), indent=1)[:5000]
    for form in ("str lone surrogate", "str lone surrogate only", "str subclass lone surrogate"):
        assert pin[f"deep MineFields {form}"]["lines"][0]["type"] == "string_unicode", form
    refused = pin["deep Mine 100000 arrays str"]
    assert refused["raised"] == "ValidationError" and refused["lines"][0]["type"] == "json_invalid"
    assert pin["deep Mine metadata of objects 250 deep str"]["lines"][0]["type"] == "json_invalid"


def test_the_probe_asks_what_it_is_for(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert len(pin) > 5000
    assert pin["protocore.contracts.types.Message message bytes"]["made"] == "Message"
    assert pin["protocore.contracts.types.Message message bytearray"]["made"] == "Message"
    assert pin["protocore.contracts.types.Message message int"]["lines"][0]["type"] == "json_type"
    assert pin["protocore.contracts.types.Message bytes not UTF-8"]["raised"] == "ValidationError"
    for case in ("protocore.contracts.types.Message str lone surrogate", "subclass Plain str lone surrogate only",
                 "protocore.contracts.config.ConstantGroup str subclass lone surrogate"):
        assert pin[case]["lines"][0]["type"] == "string_unicode", case


def test_a_subclass_reads_bytes_too() -> None:
    from protocore.contracts.types import Message

    class Mine(Message):
        tag: str = "t"

    made = Mine.model_validate_json(b'{"role": "user", "tag": "x"}')
    assert made.tag == "x" and type(made) is Mine
    with pytest.raises(Exception) as caught:
        Mine.model_validate_json(5)
    assert type(caught.value).__name__ == "ValidationError" and caught.value.title == "Mine"
