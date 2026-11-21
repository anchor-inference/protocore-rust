# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``model_post_init`` of a subclass of a native model is called where Pydantic calls it.

``test_types_model_post_init_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel: for subclasses of
``Message`` (with and without fields of their own, with validators, through a
mixin, one level deeper), ``HookResult``, ``AttemptLedger`` (whose own
``model_post_init`` initialises its private attributes) and
``LoopConstants``, whether each way of making an instance calls the method,
with which ``context``, and in which order against the validators.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_model_post_init_probe.py")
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
    differ = {k: (pin[k], wheel[k]) for k in pin if pin[k] != wheel[k]}
    assert not differ, json.dumps(differ, indent=1)[:6000]


def test_the_probe_sees_the_method_called(answers: tuple[dict, dict]) -> None:
    # The comparison means something only if the pin calls it at all.
    pin, _ = answers
    assert pin["Plain init"]["events"] == [["post_init", "Plain", "None", "<MessageRole.user: 'user'>"]]
    assert pin["Plain model_validate context"]["events"][0][2] == "{'k': 1}"
    assert pin["Silent init"]["events"] == []


def test_a_subclass_without_the_method_keeps_the_native_constructors() -> None:
    # Decided when the class is made: nothing is put between a call and
    # the native class for a subclass that defines no model_post_init.
    from protocore.contracts.types import Message

    class Silent(Message):
        pass

    for name in ("model_validate", "model_validate_json", "model_construct"):
        assert name not in vars(Silent), name


def test_a_subclass_of_a_constant_group_defining_it_is_refused_when_it_is_made() -> None:
    # The native group is built in the crate by constructors of its own,
    # which never call it: refused loudly rather than passed over.
    from protocore._rs import UnbuiltError
    from protocore.contracts.config import ConstantGroup

    with pytest.raises(UnbuiltError, match=r"ConstantGroup\.model_post_init is not built yet"):
        class _Group(ConstantGroup):
            def model_post_init(self, context, /):  # noqa: ANN001, ANN202
                return None
