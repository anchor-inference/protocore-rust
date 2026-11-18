# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A bad call of a native callable raises the exception the pin's signature raises.

Every public function and class of the pin's modules is called the ways its
signature refuses (``test_types_call_error_type_probe.py``), on the pin and
on the wheel's native callables. The type of what each raises is the pin's,
on every call: a host's ``except TypeError`` around a call is met as on the
pin. The text is not compared: where a native callable binds its arguments
with PyO3, PyO3 writes it (an accepted deviation, ``docs/native.md``), so a
host must not read the text of a ``TypeError`` of a bad call.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_call_error_type_probe.py")


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _run(*args: str) -> None:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]


@pytest.fixture(scope="module")
def answers(tmp_path_factory) -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    work = tmp_path_factory.mktemp("call-error-type")
    cases, pin, wheel = work / "cases.json", work / "pin.json", work / "wheel.json"
    _run(str(tree), str(cases), str(pin))
    _run(str(cases), str(wheel))
    return json.loads(pin.read_text()), json.loads(wheel.read_text())


def test_each_side_is_what_it_claims(answers) -> None:
    pin, wheel = answers
    assert str(_pinned_tree()) in pin["source"]
    assert str(_pinned_tree()) not in wheel["source"]


def test_every_bad_call_of_a_native_callable_raises_the_pin_s_type(answers) -> None:
    pin, wheel = answers
    expected = {(a["qual"], a["case"]): a["type"] for a in pin["answers"]}
    # Every public callable the wheel makes natively is asked.
    assert len(wheel["answers"]) > 2000
    assert len({a["qual"] for a in wheel["answers"]}) > 400
    differing = [(a["qual"], a["case"], expected[(a["qual"], a["case"])], a["type"])
                 for a in wheel["answers"] if expected[(a["qual"], a["case"])] != a["type"]]
    assert not differing, differing[:20]
