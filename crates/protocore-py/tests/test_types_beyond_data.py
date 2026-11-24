# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A dump to JSON text keeps an integer past 64 bits beside a value that is not data.

``MemoryWriteVerdict.metadata`` holds an integer past 64 bits and
``result_metadata`` a set (or bytes, a tuple, an object): the text of
``model_dump_json`` writes the integer as its digits and the set as a list,
with the caller's ``indent`` and ``ensure_ascii``, as the pin does. The same
for a model whose field is a host object (``TurnEvent.payload``).
``test_types_beyond_data_probe.py`` asks the pinned checkout, on the reference
interpreter, and the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_beyond_data_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probe_sees_the_integer_and_the_set(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    text = pin["MemoryWriteVerdict: big first, set: dump_json"]["value"]
    assert '"n":1180591620717411303424' in text and '"s":[1,2]' in text
    assert '"n":1180591620717411303424' in pin["TurnEvent: set: dump_json"]["value"]


def test_the_digits_are_written_not_a_float() -> None:
    from protocore.contracts.memory import MemoryWriteVerdict

    verdict = MemoryWriteVerdict(metadata={"n": 2**70}, result_metadata={"s": {1, 2}})
    text = verdict.model_dump_json()
    assert '"n":1180591620717411303424' in text
    assert json.loads(text)["result_metadata"] == {"s": [1, 2]}
