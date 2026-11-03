# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The installed facade against the pin: files, kinds, names, dataclasses, types.

Each check is a mode of ``export/scripts/check_surface.py`` or
``gen_facade.py --check --installed``, run on the package this interpreter
imports - the wheel, not the source tree. ``PROTOCORE_PINNED_TREE`` names the
pinned checkout (the gate sets it); without it the scripts check it out.
"""
from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = REPO_ROOT / "export" / "scripts"
sys.path.insert(0, str(SCRIPTS))

import check_surface  # noqa: E402

# Dataclasses of the pin an area binds natively without the dataclass
# emulation yet, by name, with whose work closes the gap. A class here is
# expected to fail the parity check; once it passes, the entry is stale and
# shows as XPASS.
KNOWN_DATACLASS_GAPS = {
    "protocore.contracts.tool_roles.ToolRoleMap": "the types area binds it natively; the dataclass emulation "
                                                  "(__dataclass_fields__, __dataclass_params__) is not built yet",
    "protocore.runtime.chain_parser.CommandSegment": "the leaves area binds it natively as a frozen class; the "
                                                     "dataclass emulation of the types area is not built yet",
    "protocore.runtime.context.budgets.TokenBudgets": "the rc area binds it natively as a frozen class; the "
                                                      "dataclass emulation of the types area is not built yet",
}


def _pinned() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    from _upstream import pinned_tree

    return pinned_tree()


def _run(script: str, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-P", str(SCRIPTS / script), *args, "--upstream", str(_pinned())],
        capture_output=True, text=True, cwd=str(REPO_ROOT),
    )


def _assert_ok(out: subprocess.CompletedProcess[str]) -> None:
    assert out.returncode == 0, out.stdout[-4000:] + out.stderr[-4000:]


def test_installed_package_is_what_the_pin_gives() -> None:
    _assert_ok(_run("gen_facade.py", "--check", "--installed", sys.executable))


def test_every_module_holds_only_what_its_kind_allows() -> None:
    _assert_ok(_run("check_surface.py", "--kinds", "--python", sys.executable))


def test_every_module_imports_with_the_pins_all_and_names() -> None:
    out = _run("check_surface.py", "--surface")
    _assert_ok(out)
    assert "169 modules" in out.stdout


def test_mypy_strict_reads_every_public_name_through_the_stubs() -> None:
    _assert_ok(_run("check_surface.py", "--mypy"))


def _built_dataclasses() -> list[object]:
    modules, table = check_surface.built_dataclasses(_pinned())
    params = []
    for entry, obj in table:
        if obj is None:
            continue
        marks = []
        if entry["name"] in KNOWN_DATACLASS_GAPS:
            marks.append(pytest.mark.xfail(reason=KNOWN_DATACLASS_GAPS[entry["name"]], strict=False))
        params.append(pytest.param(entry, obj, modules, id=entry["name"], marks=marks))
    return params


@pytest.mark.parametrize(("entry", "obj", "modules"), _built_dataclasses())
def test_built_dataclass_has_the_pins_shape(entry: dict, obj: object, modules: dict) -> None:
    assert check_surface.dataclass_problems(entry["name"], obj, modules, entry) == []
