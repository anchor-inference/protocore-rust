# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``resume_from_snapshot`` calls ``query_engine``'s ``migrate_snapshot`` when it is awaited, as on the pin.

``test_resume_migrate_lookup_probe.py`` asks the same questions of the
pinned checkout, on the reference interpreter, and of the wheel: which
module's name a patch must replace, and whether the migration and a refusal
happen when the coroutine is made or when it is awaited.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_resume_migrate_lookup_probe.py")
ROOT = Path(__file__).resolve().parents[3]


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _reference_python() -> str:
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


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel)
    differ = {k: (pin[k], wheel.get(k)) for k in pin if pin[k] != wheel.get(k)}
    assert not differ, json.dumps(differ, indent=1)[:6000]


def test_the_pin_answers_what_this_test_is_about(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["patched on query_engine"] == ["query_engine"]
    assert pin["patched on contracts.snapshot"] == []
    assert pin["made and closed, never awaited"] == []
    assert pin["a patch that raises"] == "await"
