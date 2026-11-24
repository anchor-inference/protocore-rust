# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``exclude_defaults`` measures a nested model and a host field as the pin does.

``test_types_defaults_nested_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

import pytest

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_defaults_nested_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:8000]


def test_the_probe_sees_what_the_pin_does(answers: tuple[dict, dict]) -> None:
    # The comparison means something only if the pin's answers differ by the
    # rebuild order: the container's schema keeps the nested defaults it was made with.
    pin, _ = answers
    assert "reasoning_content" not in json.dumps(pin["nested after the nested rebuild"])
    assert "reasoning_content" in json.dumps(pin["nested after the nested rebuild, shown"])
    assert "reasoning_content" not in json.dumps(pin["container rebuilt, zz"])
    assert "reasoning_content" in json.dumps(pin["container rebuilt, None"])
    assert pin["host default assigned, not rebuilt"] == {"value": None}
    assert pin["host default rebuilt"] == {"value": "<RunScopedState>"}
    assert pin["host subclass made before the change"] == {"value": None}


def test_no_dump_reaching_a_nested_model_is_refused(answers: tuple[dict, dict]) -> None:
    _, wheel = answers
    refused = {k: v for k, v in wheel.items() if "UnbuiltError" in json.dumps(v)}
    assert not refused, refused
