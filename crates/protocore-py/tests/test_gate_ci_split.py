# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What lets the CI cut the gate into jobs: ``GATE_STEPS`` of ``scripts/gate.sh``
and the wheels one job builds for the others (``GATE_WHEELS_FROM`` of
``run_upstream_tests.py``), taken only when they are this commit's and every
byte is the one their manifest names (``gate_manifest.py``)."""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "export" / "scripts"))

import gate_manifest  # noqa: E402
import run_upstream_tests as runner  # noqa: E402

HEAD = "a" * 40


def test_gate_sh_refuses_a_group_it_does_not_have() -> None:
    env = {k: v for k, v in os.environ.items() if k != "PROTOCORE_UPSTREAM_REV"}
    done = subprocess.run([str(ROOT / "scripts" / "gate.sh")], cwd=ROOT, capture_output=True, text=True,
                          env={**env, "GATE_STEPS": "lint,tests", "GATE_LOG_DIR": "target/gate-steps-test"})
    assert done.returncode == 2
    assert "GATE_STEPS names tests; the groups are lint,rust,checks,upstream,bench" in done.stdout
    assert done.stdout.rstrip().endswith("gate             FAIL")


def test_every_step_of_gate_sh_belongs_to_a_group() -> None:
    lines = (ROOT / "scripts" / "gate.sh").read_text(encoding="utf-8").splitlines()
    stack: list[bool] = []
    outside = []
    for line in lines:
        if line.startswith("if "):
            stack.append(line.startswith("if want "))
        elif line == "fi":
            stack.pop()
        elif line.startswith("run ") and not any(stack) and not line.startswith("run stale_ext "):
            outside.append(line)
    assert not stack
    assert outside == []


def _wheels(tmp_path: Path, head: str = HEAD, features: dict | None = None, extra_gate: bool = False) -> Path:
    """A build's directory as the wheels job leaves it, with its manifest (``gate_manifest.write``)."""
    features = features if features is not None else {"gate": "gate", "release": None}
    folder = tmp_path / "ci-wheels"
    for kind in ("gate", "release", "sdist"):
        (folder / kind).mkdir(parents=True)
        (folder / kind / "build-info.json").write_text(json.dumps(
            {"arch": "x86_64", "features": features.get(kind), "image": "image@sha256:" + "0" * 64}))
    for kind in ("gate", "release"):
        (folder / kind / f"protocore_rust-0-cp312-abi3-manylinux_2_28_x86_64.{kind}.whl").write_bytes(
            f"the {kind} wheel".encode())
    if extra_gate:
        (folder / "gate" / "other.whl").write_bytes(b"another")
    (folder / "sdist" / "protocore_rust-0.tar.gz").write_bytes(b"the sdist")
    gate_manifest.write(folder, head)
    return folder


@pytest.fixture
def clean_tree(monkeypatch):
    monkeypatch.setattr(runner, "_tree_state", lambda: (HEAD, []))


def test_no_given_wheels_without_the_variable(monkeypatch) -> None:
    monkeypatch.delenv(runner.WHEELS_FROM_ENV, raising=False)
    assert runner._given_wheels() is None


def test_the_wheels_of_this_commit_are_taken(tmp_path, monkeypatch, clean_tree) -> None:
    monkeypatch.setenv(runner.WHEELS_FROM_ENV, str(_wheels(tmp_path)))
    given = runner._given_wheels()
    assert sorted(given) == ["gate", "release"]
    assert given["gate"][0].name.endswith(".gate.whl") and given["release"][0].name.endswith(".release.whl")
    assert "as its manifest says" in given["gate"][1]
    assert runner._obtain_wheels("3.12.13", "") == given


def _replace_bytes(folder: Path) -> Path:
    wheel = next((folder / "gate").glob("*.whl"))
    wheel.write_bytes(wheel.read_bytes().replace(b"gate", b"evil"))
    return folder


def _other_sums(folder: Path) -> Path:
    (folder / "SHA256SUMS").write_text("0" * 64 + "  gate/x.whl\n")
    return folder


def _stray(folder: Path) -> Path:
    (folder / "release" / "stray.whl").write_bytes(b"not built here")
    return folder


@pytest.mark.parametrize(("make", "complaint"), [
    (lambda tmp: _wheels(tmp, head="b" * 40), "built at bbbb"),
    (lambda tmp: _wheels(tmp, features={"gate": None, "release": None}), "built with features None"),
    (lambda tmp: tmp, "no readable manifest.json"),
    (lambda tmp: _replace_bytes(_wheels(tmp)), "has sha256"),
    (lambda tmp: _other_sums(_wheels(tmp)), "SHA256SUMS and manifest.json do not name the same"),
    (lambda tmp: _stray(_wheels(tmp)), "release/stray.whl is not in manifest.json"),
    (lambda tmp: _wheels(tmp, extra_gate=True), "2 wheels in gate/"),
])
def test_wheels_of_another_build_are_refused(tmp_path, monkeypatch, clean_tree, make, complaint) -> None:
    monkeypatch.setenv(runner.WHEELS_FROM_ENV, str(make(tmp_path)))
    with pytest.raises(SystemExit, match=complaint):
        runner._given_wheels()


def test_a_tree_that_is_not_its_commit_takes_no_wheels(tmp_path, monkeypatch) -> None:
    monkeypatch.setattr(runner, "_tree_state", lambda: (HEAD, ["?? stray.txt"]))
    monkeypatch.setenv(runner.WHEELS_FROM_ENV, str(_wheels(tmp_path)))
    with pytest.raises(SystemExit, match="the tree is not its commit"):
        runner._given_wheels()


def test_the_manifest_command_refuses_a_replaced_byte(tmp_path) -> None:
    folder = _wheels(tmp_path)
    script = ROOT / "export" / "scripts" / "gate_manifest.py"
    ok = subprocess.run([sys.executable, str(script), "verify", str(folder), "--commit", HEAD],
                        capture_output=True, text=True)
    assert ok.returncode == 0, ok.stderr
    assert "3 files at " + HEAD in ok.stdout
    sums = subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=folder, capture_output=True, text=True)
    assert sums.returncode == 0, sums.stdout + sums.stderr
    sdist = folder / "sdist" / "protocore_rust-0.tar.gz"
    sdist.write_bytes(b"the sdisT")
    bad = subprocess.run([sys.executable, str(script), "verify", str(folder), "--commit", HEAD],
                         capture_output=True, text=True)
    assert bad.returncode == 1
    assert "refused: " in bad.stderr and "sdist/protocore_rust-0.tar.gz has sha256" in bad.stderr
