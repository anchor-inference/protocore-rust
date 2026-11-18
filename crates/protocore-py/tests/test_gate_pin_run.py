# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A node of the pin that starts a child interpreter runs, and passes, on the installed wheel;
a requirement on ``protocore`` is met by the installed wheel.

``test_token_counting_parity.py::test_the_native_estimator_can_be_switched_off_from_the_environment``
starts ``python -c "import protocore.runtime.token_counting ..."``. From the
pinned checkout that child imports the pin's pure-Python package, reads
``NATIVE_ACTIVE == False`` and the node fails: a fact about the way it was run,
not about the wheel. ``export/scripts/gate_pin_run.py`` runs it with the
gate's child hook and ``PYTHONSAFEPATH``, so the child imports the wheel.

The test makes a venv of its own that holds a copy of the installed wheel's
files, so the hook never touches the environment the tests run in.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
import sysconfig
from pathlib import Path

import protocore

ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = ROOT / "export" / "scripts"
sys.path.insert(0, str(SCRIPTS))

import gate_pin_run  # noqa: E402
import run_upstream_tests as gate  # noqa: E402

NODE = ("tests/unit/runtime/test_token_counting_parity.py"
        "::test_the_native_estimator_can_be_switched_off_from_the_environment")


def _pinned() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    from _upstream import pinned_tree

    return pinned_tree()


def _venv_with_the_installed_wheel(tmp_path: Path) -> Path:
    """A venv whose own site-packages holds a copy of this wheel and whose ``.pth`` reaches the test packages."""
    venv = tmp_path / "venv"
    subprocess.run([sys.executable, "-m", "venv", "--without-pip", str(venv)], check=True)
    own = Path(subprocess.run([str(venv / "bin" / "python"), "-c", "import sysconfig; print(sysconfig.get_paths()['purelib'])"],
                              check=True, capture_output=True, text=True).stdout.strip())
    here = Path(sysconfig.get_paths()["purelib"])
    package = Path(protocore.__file__).resolve().parent
    assert package.parent == here.resolve(), f"protocore is {package}, not in the site-packages {here}"
    shutil.copytree(package, own / "protocore", ignore=shutil.ignore_patterns("__pycache__"))
    for name in ("protocore", "protocore_rust"):
        for info in here.glob(f"{name}-*.dist-info"):
            shutil.copytree(info, own / info.name)
    # The test packages (pytest, pytest-asyncio, ...) of this environment, after the venv's own protocore.
    (own / "zz_test_packages.pth").write_text(str(here) + "\n", encoding="utf-8")
    return venv


def test_the_child_interpreter_of_the_parity_node_imports_the_wheel_and_the_node_passes(tmp_path: Path, monkeypatch) -> None:
    root = _pinned()
    assert (root / NODE.split("::")[0]).is_file(), f"{NODE} is not in the pinned checkout {root}"
    venv = _venv_with_the_installed_wheel(tmp_path)
    monkeypatch.setattr(gate, "GATE_DIR", tmp_path / "gate")
    summary = gate_pin_run.run(venv, [NODE], root)
    assert summary["outcomes"] == {NODE: "passed"}, summary["outcomes"]
    # The hook was taken out again: the venv holds no pointer and no .pth of it.
    leftovers = sorted(p.name for p in venv.rglob("*") if "gate_child" in p.name or p.name == "protocore-gate.json")
    assert leftovers == [], leftovers



def test_a_requirement_on_the_distribution_protocore_is_met_by_the_installed_wheel(tmp_path: Path) -> None:
    """What a host's ``protocore==X`` meets once the wheel is installed first: nothing to fetch.

    ``--offline`` makes a resolver that wants the index fail, so a pass means
    the requirement was satisfied by the record the wheel installed.
    """
    uv = shutil.which("uv")
    assert uv, "uv is not on PATH (scripts/gate_binding_env.sh and the gate both need it)"
    venv = _venv_with_the_installed_wheel(tmp_path)
    version = protocore.__version__
    base = [uv, "pip", "install", "--offline", "--no-cache", "--python", str(venv / "bin" / "python"), "--dry-run", "--no-deps"]
    met = subprocess.run([*base, f"protocore=={version}"], capture_output=True, text=True)
    assert met.returncode == 0, met.stderr
    assert "Would install" not in met.stderr + met.stdout
    # Another version is not met, and offline it cannot be fetched: the wheel is not silently replaced.
    other = subprocess.run([*base, "protocore==0.0.1"], capture_output=True, text=True)
    assert other.returncode != 0
