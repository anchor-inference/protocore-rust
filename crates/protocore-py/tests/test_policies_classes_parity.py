# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The turn-policy classes and their modules' helpers against the pin.

``test_policies_classes_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel: every policy class
built from recording callables and applied at each of its coordinates to a
range of turns (directly, through a subclass that wraps ``apply``, and in a
host's own policy set driven by a real turn), the verdict readers of
``provider_failure``, the helpers of ``sibling_walk``, ``TruncationSalvage``,
the constants, and ``loop_strategies._normalised_deltas`` /
``_plan_max_tokens`` / ``_logger``. Every answer must be the pin's.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_policies_classes_probe.py")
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


def test_the_matrix_is_asked(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    applied = [k for k, v in pin.items() if isinstance(v, dict) and "outcome" in v]
    # every class, every coordinate, turns ending each way
    assert len(applied) > 1500
    directives = {pin[k]["outcome"]["directive"] for k in applied}
    assert directives == {"proceed", "restart_turn", "end_turn"}
    assert any(pin[k]["raised"] for k in applied)
    assert set(pin) == set(wheel)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    differ = {k: (pin[k], wheel.get(k)) for k in pin if pin[k] != wheel.get(k)}
    assert not differ, json.dumps(dict(list(differ.items())[:5]), indent=1)[:6000]


def test_a_hosts_set_runs_the_classes_in_a_real_turn(answers: tuple[dict, dict]) -> None:
    _, wheel = answers
    floor = wheel["engine.answer_floor"]
    assert floor["raised"] is None
    assert floor["log"][:4] == ["applies", "pointer", "spend_short_answer_repair", "append_repair"]
    assert wheel["engine.answer_floor.subclass"]["by"][0] == "subclass"
