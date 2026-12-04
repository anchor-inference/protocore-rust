# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A history or run cause the models refuse for depth is their ``ValidationError``, as on the pin.

``test_resume_deep_validation_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

from pin_compare import differ, fixture_of

# The pin's snapshot of a deep history fails there before anything is compared.
pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="pydantic-core guards the depth of a serialization with a lower "
                                "limit on Windows, for the pin's models too")

PROBE = Path(__file__).with_name("test_resume_deep_validation_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:8000]


def test_the_pin_raises_the_models_error(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["history metadata depth 150"]["ok"] is True
    for name in ("history metadata depth 300", "run_cause depth 300", "history tool arguments depth 300"):
        assert pin[name]["raised"] == ["ValidationError", "ValueError"], (name, pin[name])
        assert pin[name]["changed"] is False
