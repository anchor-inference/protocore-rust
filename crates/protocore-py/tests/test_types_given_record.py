# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A model built from a dictionary records the fields supplied as the pin does, nested models included.

``test_types_given_record_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_given_record_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probe_sees_the_record_of_the_keys(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["minimal fields_set"]["value"] == ["role"]
    assert pin["text block fields_set"]["value"] == [["kind", "text"]]
    assert pin["blocks exclude_unset"]["value"]["metadata"] == {"k": {"deep": [1, {"x": None}]}}
