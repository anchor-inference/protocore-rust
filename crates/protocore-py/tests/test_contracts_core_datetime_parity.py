# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The datetime fields of the contract models against the pin, on a corpus of edge values.

``test_contracts_core_datetime_probe.py`` asks the pinned checkout and the
wheel the same questions: ``Message.created_at`` and ``Event.created_at`` given
text (as a JSON document and as a Python ``str``), unix times and Python
``datetime`` values - microseconds and their cut, 0001-01-01 and 9999-12-31
with offsets that move the instant past either end, ``Z`` against ``+00:00``,
offsets with and without a colon, leap days, a leap second, other separators,
bare dates and garbage - and reports what the field holds, its JSON-mode dump,
its ``model_dump_json`` text and the validation error of a refused input.

What the wheel writes as JSON from a JSON document is the pin's for every
input, and so is every refusal of one. Two differences are known and listed
in ``KNOWN_DIFFERENT``; each must keep its form, and no other may appear:

* the value read back into Python (the attribute, a python-mode dump) of a
  naive or non-UTC input is an aware UTC ``datetime`` of the same instant (the
  pin keeps it naive, or at its own offset); one whose UTC instant falls in
  the year 0 or 10000 raises ``ValueError`` when it is read;
* a Python ``datetime`` given to the field is held as its UTC instant (the
  pin keeps its offset, or its naivety), and a ``date`` or an offset with
  seconds is refused.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_contracts_core_datetime_probe.py")
ROOT = Path(__file__).resolve().parents[3]

#: The parts of an answer that read the value back into Python.
READ_BACK = {"holds", "python_mode"}


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _reference_python() -> str:
    """The reference interpreter of the gate, when it is made; this one otherwise
    (the pinned tree first on its path either way)."""
    made = ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"
    return os.environ.get("PROTOCORE_REFERENCE_PYTHON") or (str(made) if made.exists() else sys.executable)


def _answers(python: str, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(_reference_python(), str(tree)), _answers(sys.executable)


def _naive_or_offset(answer: object) -> bool:
    """The pin holds a naive value or one at a non-zero offset."""
    held = answer.get("holds") if isinstance(answer, dict) else None
    return isinstance(held, list) and held[0] == "datetime" and held[2] != 0.0


def test_the_corpus_is_asked(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel)
    assert len(pin) > 250
    refused = [k for k, v in pin.items() if isinstance(v, list) and v[0] == "raised"]
    accepted = [k for k, v in pin.items() if isinstance(v, dict)]
    assert len(refused) > 40 and len(accepted) > 150


def test_json_documents_are_written_and_refused_as_the_pin_does(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    differ = {}
    for key, expected in pin.items():
        if ".python <" in key:
            continue
        got = wheel[key]
        if isinstance(expected, dict) and isinstance(got, dict):
            expected = {k: v for k, v in expected.items() if k not in READ_BACK}
            got = {k: v for k, v in got.items() if k not in READ_BACK}
        if expected != got:
            differ[key] = (expected, got)
    assert not differ, json.dumps(dict(list(differ.items())[:5]), indent=1)[:6000]


def test_the_value_read_back_differs_only_as_known(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    unexpected = {}
    for key, expected in pin.items():
        if ".python <" in key or not isinstance(expected, dict):
            continue
        got = wheel[key]
        if all(expected[k] == got[k] for k in READ_BACK):
            continue
        held = got["holds"]
        known = _naive_or_offset(expected) and (
            (held[0] == "datetime" and held[2] == 0.0 and got["python_mode"] == held)
            or (held[0] == "raised" and held[1][0] == "ValueError" and "out of range" in held[1][1])
        )
        if not known:
            unexpected[key] = (expected, got)
    assert not unexpected, json.dumps(dict(list(unexpected.items())[:5]), indent=1)[:6000]


#: Python values the wheel holds as their UTC instant; ``None`` for one it refuses.
KNOWN_DIFFERENT = {
    "naive": "2024-01-01T00:00:00.000001Z",
    "naive_min": "0001-01-01T00:00:00Z",
    "naive_max": "9999-12-31T23:59:59.999999Z",
    "plus_0530": "2024-01-01T06:30:00Z",
    "minus_2359": "2024-01-02T11:59:00.500000Z",
    "first_day_east": None,
    "last_day_west": None,
    "offset_seconds": None,
    "date": None,
}


def test_python_values_differ_only_as_known(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    unexpected = {}
    for key, expected in pin.items():
        if ".python <" not in key:
            continue
        name = key.split("<", 1)[1].rstrip(">")
        got = wheel[key]
        if name not in KNOWN_DIFFERENT:
            if expected != got:
                unexpected[key] = (expected, got)
            continue
        utc = KNOWN_DIFFERENT[name]
        if utc is None:
            ok = isinstance(got, list) and got[0] == "raised"
        else:
            ok = isinstance(got, dict) and got["dump_json"] == utc and got["json_mode"] == utc
        if not ok:
            unexpected[key] = (expected, got)
    assert not unexpected, json.dumps(dict(list(unexpected.items())[:5]), indent=1)[:6000]
