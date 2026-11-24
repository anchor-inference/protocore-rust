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


def _venv_minor(python: str) -> tuple[int, int] | None:
    """The ``(major, minor)`` of the interpreter of a venv, from its ``pyvenv.cfg``."""
    cfg = Path(python).parent.parent / "pyvenv.cfg"
    try:
        for line in cfg.read_text().splitlines():
            key, _, value = line.partition("=")
            if key.strip() in ("version_info", "version"):
                major, minor = value.strip().split(".")[:2]
                return int(major), int(minor)
    except (OSError, ValueError):
        pass
    return None


def reference_python() -> str:
    """The interpreter the pin is asked on: the wheel's own Python version, always.

    The text CPython writes (an ``AttributeError`` names its type by ``__name__`` up to 3.12 and
    by ``module.qualname`` from 3.13) and the tables a version carries differ between versions, so
    the pin on another version would match or differ by accident. The gate's reference venv of the
    version is ``target/gate/venv-reference[-<full version>]``, next to the one
    ``PROTOCORE_REFERENCE_PYTHON`` names; with none of this version the test fails and says so.
    """
    mine = sys.version_info[:2]
    given = os.environ.get("PROTOCORE_REFERENCE_PYTHON")
    gate = Path(given).parent.parent.parent if given else ROOT / "target" / "gate"
    candidates = ([given] if given else []) + [str(gate / "venv-reference" / "bin" / "python")]
    candidates += sorted(str(path / "bin" / "python") for path in gate.glob(f"venv-reference-{mine[0]}.{mine[1]}.*"))
    for python in candidates:
        if Path(python).exists() and _venv_minor(python) == mine:
            return python
    if not given and not (gate / "venv-reference").exists():
        return sys.executable
    pytest.fail(
        f"no reference interpreter of Python {mine[0]}.{mine[1]}: looked for {candidates}; the gate's reference "
        f"step makes target/gate/venv-reference-{mine[0]}.{mine[1]}.<patch>, or set PROTOCORE_REFERENCE_PYTHON "
        "to a venv of this version"
    )


def answers(python: str, probe: Path, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(probe), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


def pinned_and_wheel(probe: Path) -> tuple[dict, dict]:
    tree = pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return answers(reference_python(), probe, str(tree)), answers(sys.executable, probe)


def fixture_of(probe: Path, name: str = "answers"):
    @pytest.fixture(scope="module", name=name)
    def both() -> tuple[dict, dict]:
        return pinned_and_wheel(probe)

    return both


def differ(pin: dict, wheel: dict) -> dict:
    assert set(pin) == set(wheel), sorted(set(pin) ^ set(wheel))
    return {k: (pin[k], wheel[k]) for k in pin if pin[k] != wheel[k]}
