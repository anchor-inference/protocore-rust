# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The environment the binding's tests run in holds the tools the gate runs them with.

``test_mypy_strict_...`` and the facade checks of ``test_facade_surface.py``
run ``python -m mypy --strict`` on the installed wheel. An environment without
mypy (or with another version) does not make them skip: they fail, or - worse -
they pass on a mypy that is not the gate's. This test is the one place that says
so in words, and ``scripts/gate_binding_env.sh`` is how to make the environment.
"""
from __future__ import annotations

import re
import tomllib
from importlib import metadata
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]


def _locked(name: str) -> str:
    match = re.search(rf"^{re.escape(name)}==(\S+)", (ROOT / "export/gate/requirements.lock").read_text(encoding="utf-8"), re.M)
    assert match, f"export/gate/requirements.lock locks no {name}"
    return match.group(1)


def test_mypy_is_installed_at_the_version_of_the_gates_lock() -> None:
    try:
        installed = metadata.version("mypy")
    except metadata.PackageNotFoundError:
        raise AssertionError("mypy is not installed: scripts/gate_binding_env.sh <wheel> makes this environment") from None
    assert installed == _locked("mypy")


def test_the_dev_extra_names_the_versions_of_the_locks() -> None:
    project = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    dev = set(project["optional-dependencies"]["dev"])
    assert f"mypy=={_locked('mypy')}" in dev
    pins = (ROOT / "scripts/gate_pins.sh").read_text(encoding="utf-8")
    maturin = re.search(r"^GATE_MATURIN_VERSION=(\S+)", pins, re.M)
    assert maturin and f"maturin=={maturin.group(1)}" in dev


def test_the_testing_extra_is_the_pins() -> None:
    project = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    assert project["optional-dependencies"]["testing"] == ["pytest>=8.2", "pytest-asyncio>=0.23"]
