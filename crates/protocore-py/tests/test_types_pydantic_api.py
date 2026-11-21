# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The class-level names of ``pydantic.BaseModel`` on the native models answer as on the pin.

``test_types_pydantic_api_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel: ``model_rebuild``
(a changed default taken, and given back), ``model_computed_fields``,
``model_post_init``, ``model_validate_strings``, ``model_parametrized_name``
and the version 1 names with their deprecation warnings.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_pydantic_api_probe.py")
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


#: Answers that differ from the pin on purpose, each refused loudly (docs/native.md,
#: "Deviations accepted"): a dump measuring defaults after a rebuild changed one.
LOUD = {"LoopConstants dump after the rebuild": "UnbuiltError"}


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel)
    differ = {k: (pin[k], wheel.get(k)) for k in pin if pin[k] != wheel.get(k) and k not in LOUD}
    assert not differ, json.dumps(differ, indent=1)[:6000]
    for name, error in LOUD.items():
        assert wheel[name].get("raised") == error, wheel[name]


def test_a_fixture_changes_a_default_and_gives_it_back() -> None:
    from protocore.contracts.runtime_constants import LoopConstants

    name = "llm_transient_error_retry_backoff_base_seconds"
    field = LoopConstants.model_fields[name]
    original = field.default
    field.default = 0.0
    try:
        assert LoopConstants.model_rebuild(force=True) is True
        assert getattr(LoopConstants(), name) == 0.0
        assert LoopConstants().model_fields_set == set()
    finally:
        field.default = original
        LoopConstants.model_rebuild(force=True)
    assert getattr(LoopConstants(), name) == original

