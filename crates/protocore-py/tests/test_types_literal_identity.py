# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A ``Literal`` field holds the literal's own object, and a class constant is interned, as on the pin.

``test_types_literal_identity_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel: a host comparing a
hook's verdict with ``is`` (``result.action is HookActionKind.DENY``) must get
the pin's answer.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_literal_identity_probe.py")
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


def test_the_pin_hands_back_the_literals_own_objects(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    read = {k: v for k, v in pin.items() if isinstance(v, dict) and "is_literal_arg" in v}
    assert len(read) > 20
    assert all(v["is_literal_arg"] for k, v in read.items() if k not in DEFAULT_TEXT), read
    assert all(v.get("is_constant", True) for v in read.values()), read


#: What the pin itself answers for a default that is text and not a name: a
#: constant of the class body, not the literal's argument.
DEFAULT_TEXT = {"LoopConstants().steer_default_mode", "LoopConstants().follow_up_default_mode"}


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel)
    differ = {k: (pin[k], wheel.get(k)) for k in pin if pin[k] != wheel.get(k)}
    assert not differ, json.dumps(differ, indent=1)[:6000]


def test_a_default_that_is_text_is_the_class_bodys_constant(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    for answers_of in (pin, wheel):
        assert answers_of["LoopConstants() the two defaults are one object"] is True
        for field in ("steer_default_mode", "follow_up_default_mode"):
            assert answers_of[f"LoopConstants().{field} is the field's default"] is True
            assert answers_of[f"LoopConstants().{field} is an argument"] is False
            assert answers_of[f"LoopConstants(...).{field} given is an argument"] is True


def test_a_hooks_verdict_is_the_constant() -> None:
    from protocore.contracts.hooks import HookActionKind, HookResult

    verdict = "".join(["de", "ny"])
    assert HookResult(action=verdict).action is HookActionKind.DENY
    assert HookResult().action is HookActionKind.ALLOW
