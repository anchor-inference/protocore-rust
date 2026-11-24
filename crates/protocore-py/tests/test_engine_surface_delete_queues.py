# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``del engine._steer_queue`` deletes the attribute, as the pin's engine does.

``test_engine_surface_delete_queues_probe.py`` asks the same questions of the
pinned checkout, on the reference interpreter, and of the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_engine_surface_delete_queues_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:8000]


def test_the_probe_sees_the_attribute_go(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["_steer_queue del"] == {"value": None}
    assert pin["_steer_queue hasattr"] == {"value": False}
    assert pin["_steer_queue getattr"]["raised"] == "AttributeError"
    assert pin["_steer_queue snapshot"]["raised"] == "AttributeError"
    assert pin["_steer_queue in dir"] == {"value": False}
