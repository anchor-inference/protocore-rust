# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A subclass's validators and the native fields refuse an input in one ``ValidationError``, as the pin's does.

``test_types_subclass_errors_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_subclass_errors_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probe_sees_one_list_in_the_order_of_the_fields(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    kinds = [[line[0], line[1]] for line in pin["b bad + a refused"]["lines"]]
    assert kinds == [["int_parsing", ["a"]], ["value_error", ["b"]], ["default_factory_not_called", ["d"]],
                     ["default_factory_not_called", ["e"]]]
    assert [line[0] for line in pin["text missing + b bad"]["lines"]] == [
        "missing", "value_error", "default_factory_not_called", "default_factory_not_called"]
    assert pin["all omitted"]["d"] == 6 and pin["a given"]["e"] == 105


def test_a_default_factory_reads_the_native_fields_too(answers: tuple[dict, dict]) -> None:
    _, wheel = answers
    assert wheel["all omitted"]["d"] == 6 and wheel["a given"]["e"] == 105


def test_the_validators_of_the_fields_see_what_validated(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for name in ("Seen a bad, b bad", "Seen a refused, b bad, c bad", "Seen all bad"):
        assert wheel[name] == pin[name] and wheel[name]["count"] >= 2, name
