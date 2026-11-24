# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An integer past 64 bits is the number in every text the wheel writes, never the key of its stand-in.

The wheel's documents hold such an integer as an object whose one key is the
process's own (``protocore::json_utils::marker``). A text written from a
document must carry the number, as the pin writes it: the body of a request
to the native provider (the schema of a tool, ``extra_body``, the arguments of
a call; the plain, the streamed and the counting request), the originals a
compaction keeps in the blob store, the definitions and the digest of a tool
surface (read by the facade, and advertised by a turn, whose crate writes the
definitions itself), and ``ConstantGroup.model_dump_json``. A model that read the key could
write it into the arguments of a call and have the wheel read a dictionary as
an integer.

``test_types_big_integer_text_probe.py`` asks the pinned checkout, on the
reference interpreter, and the wheel.
"""
from __future__ import annotations

import json
from pathlib import Path

from pin_compare import differ, fixture_of

HERE = Path(__file__).parent
texts = fixture_of(HERE / "test_types_big_integer_text_probe.py", "texts")

#: the places the probe asks; a case it drops is a place no longer asked
PLACES = {
    "constant group: dump json", "constant group: dump json indent", "originals: payload", "originals: pointer",
    "provider: complete", "provider: stream", "provider: tokenize body", "provider: tokenize count",
    "surface: definitions", "surface: digest", "turn: advertised digest", "turn: advertised digest is the surface's",
}


def test_every_text_is_the_pins(texts: tuple[dict, dict]) -> None:
    pin, wheel = texts
    assert set(wheel) == PLACES
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_no_text_names_the_stand_in(texts: tuple[dict, dict]) -> None:
    _, wheel = texts
    named = []
    for case, answer in wheel.items():
        items = answer if isinstance(answer, list) else [answer]
        named += [case for item in items if isinstance(item, dict) and item.get("marker")]
    assert not named, named
