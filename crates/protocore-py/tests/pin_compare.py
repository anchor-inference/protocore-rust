# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Run a probe script on the pinned checkout and on the wheel, and compare the answers.

A probe is a script that imports ``protocore`` from wherever ``sys.path`` finds
it (the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. ``pinned_and_wheel``
asks both; the reference interpreter is ``PROTOCORE_REFERENCE_PYTHON`` or the
gate's, the pinned checkout ``PROTOCORE_PINNED_TREE`` or the one
``export/UPSTREAM`` names.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]


def pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def reference_python() -> str:
    made = ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"
    return os.environ.get("PROTOCORE_REFERENCE_PYTHON") or (str(made) if made.exists() else sys.executable)


def answers(python: str, probe: Path, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(probe), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


def pinned_and_wheel(probe: Path, same_interpreter: bool = False) -> tuple[dict, dict]:
    tree = pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return answers(sys.executable if same_interpreter else reference_python(), probe, str(tree)), answers(sys.executable, probe)


def fixture_of(probe: Path, same_interpreter: bool = False):
    """The fixture of a test's probe. ``same_interpreter`` asks the pin on the interpreter running the
    wheel, for a probe whose answers carry what CPython of that version writes (the text of an
    ``AttributeError`` names the type as the version names it)."""

    @pytest.fixture(scope="module", name="answers")
    def both() -> tuple[dict, dict]:
        return pinned_and_wheel(probe, same_interpreter)

    return both


def differ(pin: dict, wheel: dict) -> dict:
    assert set(pin) == set(wheel), sorted(set(pin) ^ set(wheel))
    return {k: (pin[k], wheel[k]) for k in pin if pin[k] != wheel[k]}
