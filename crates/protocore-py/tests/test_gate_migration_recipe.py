# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The host recipes of ``docs/migration.md`` (section 5) keep the adapters' extras.

A recipe drops the requirement on ``protocore`` and asks for ``protocore-rust``
instead. Dropping ``protocore[openai]`` drops ``httpx`` with it, so every
place the recipe asks for ``protocore-rust`` asks for it with the extras, the
wheel has the pin's extras with the pin's requirements, and the check after
the recipe imports the adapters those extras serve, not only the base.

The recipes themselves run as written, in clean environments with uv, uv pip
and pip, on every release's wheel (``scripts/gate_migration_recipe.sh``, the
``recipe`` job of ``release.yml``, which ``check_workflow.py`` holds there);
this test holds the text and the metadata to what is run, offline.
"""
from __future__ import annotations

import os
import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
EXTRAS = {"openai", "mcp", "testing"}


def _section() -> str:
    text = (ROOT / "docs" / "migration.md").read_text(encoding="utf-8")
    start = text.index("## 5. ")
    return text[start:text.index("\n## 6. ", start)]


def _pinned_pyproject() -> dict:
    tree = Path(os.environ.get("PROTOCORE_PINNED_TREE") or ROOT / "export" / "pinned")
    if not (tree / "pyproject.toml").is_file():
        upstream = dict(
            line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
            if "=" in line and not line.startswith("#")
        )
        tree = ROOT / "export" / "pinned" / upstream["commit"].strip()
    return tomllib.loads((tree / "pyproject.toml").read_text(encoding="utf-8"))


def test_every_request_for_the_wheel_carries_extras() -> None:
    section = _section()
    blocks = re.findall(r"```(?:toml|bash)\n(.*?)```", section, re.S)
    code = "\n".join(blocks)
    installs = [line for line in code.splitlines()
                if "protocore-rust" in line and not line.lstrip().startswith("#")
                and "path =" not in line]
    installs += [line for line in code.splitlines() if "pip install" in line and ".whl" in line]
    assert installs, "no recipe asks for the wheel"
    named: set[str] = set()
    for line in installs:
        found = re.findall(r"(?:protocore-rust|\.whl)\[([a-z,]+)\]", line)
        assert found, f"asks for the wheel without the extras: {line.strip()}"
        for group in found:
            named |= set(group.split(","))
    assert named == EXTRAS, named


def test_the_wheel_has_the_pins_extras() -> None:
    ours = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    extras = ours["project"]["optional-dependencies"]
    pins = _pinned_pyproject()["project"]["optional-dependencies"]
    for name in EXTRAS:
        assert extras[name] == pins[name], name


def test_the_check_after_the_recipe_imports_the_adapters() -> None:
    section = _section()
    check = re.findall(r"```python\n(.*?)```", section, re.S)[-1]
    for module in ("protocore.providers.openai_compat", "protocore.mcp.http"):
        assert f"import {module}" in check or f", {module}" in check, module
    assert "req.specifier.contains(protocore.__version__" in check
