# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The order of the keys of every dictionary a model hands out, moved in place, is the host's.

``test_engine_surface_metadata_order.py`` asks it of a message's ``metadata``; the
dictionaries inside a message (a block's ``metadata``, an image's, a reasoning item) and
the ones of the other models are asked here, of the pinned checkout on the reference
interpreter and of the wheel (``test_types_map_order_probe.py``): every dump, the copy,
and the history of an engine.
"""
from __future__ import annotations

import json
from pathlib import Path

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_map_order_probe.py")
answers = fixture_of(PROBE)


def test_every_dump_lists_the_keys_as_the_pins_does(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probe_moves_the_keys_it_asks_about(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    moved = pin["message a block's metadata, every key"]["model_dump"]
    assert moved[0] == [["n", "c", "b", "a"]]
    kept = pin["message an image's metadata, one key"]["snapshot"]
    assert kept[0] == [["b", "c", "n", "a"]]
