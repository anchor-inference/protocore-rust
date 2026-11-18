# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The query-b names against the pin.

``test_query_b_probe.py`` asks the same questions of the pinned checkout and
of the wheel; every answer must be the pin's, an exception the pin raises
included. A name joins the matrix by cases in the probe's ``CASES``; the tests
below need no change.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_query_b_probe.py")


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _answers(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


def _cases() -> list[str]:
    sys.path.insert(0, str(PROBE.parent))
    try:
        import test_query_b_probe as probe
    finally:
        sys.path.pop(0)
    return sorted(probe.CASES)


@pytest.mark.parametrize("case", _cases())
def test_the_wheel_answers_as_the_pin(answers: tuple[dict, dict], case: str) -> None:
    pin, wheel = answers
    pending = PENDING_CLASSES.get(case)
    if pending and wheel[case][:2] == ["raised", "UnbuiltError"] and pending in wheel[case][2]:
        pytest.xfail(f"{pending} is built by another area")
    assert wheel[case] == pin[case]


#: Names the probe cannot ask on its own: the turn the facade's ``_query``
#: drives (``_projected_turn_events`` is its body, run by the pin's turn
#: tests), and a function whose context is the round's bundle
#: (``_tool_surface_advertised_payload``, run inside every round).
DRIVEN_BY_THE_TURN = {"_projected_turn_events", "_tool_surface_advertised_payload"}

#: The raw turn streams, asked by ``test_query_b_raw_probe.py``.
RAW_PROBE = PROBE.with_name("test_query_b_raw_probe.py")

#: Cases whose answer is an object of a class of this module another area
#: builds: the wheel raises the class's ``UnbuiltError`` until it lands.
PENDING_CLASSES = {"_maybe_place_background_wakes": "_BackgroundWakeOutcome"}


def test_every_name_of_the_area_is_asked() -> None:
    names = set()
    fragment = PROBE.parents[3] / "export" / "facade" / "native.d" / "query-b.toml"
    for line in fragment.read_text().splitlines():
        line = line.strip().strip(",").strip('"')
        if line.startswith("protocore.runtime.query."):
            names.add(line.rsplit(".", 1)[1])
    source = PROBE.read_text() + RAW_PROBE.read_text()
    missing = sorted(n for n in names - DRIVEN_BY_THE_TURN if n not in source)
    assert not missing, missing


def test_no_name_of_the_area_is_a_stand_in() -> None:
    import protocore._rs as rs

    fragment = PROBE.parents[3] / "export" / "facade" / "native.d" / "query-b.toml"
    listed = {
        line.strip().strip(",").strip('"')
        for line in fragment.read_text().splitlines()
        if line.strip().startswith('"protocore.')
    }
    assert listed
    assert not listed & set(rs.unbuilt_names())
