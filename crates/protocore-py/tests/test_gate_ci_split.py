# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What lets the CI cut the gate into jobs: ``GATE_STEPS`` of ``scripts/gate.sh``
and the wheels one job builds for the others (``GATE_WHEELS_FROM`` of
``run_upstream_tests.py``), taken only when they are this commit's."""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "export" / "scripts"))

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


def _wheels(tmp_path: Path, head: str = HEAD, features: dict | None = None) -> Path:
    folder = tmp_path / "ci-wheels"
    for kind in ("gate", "release"):
        (folder / kind).mkdir(parents=True)
        (folder / kind / f"protocore_rust-0-cp312-abi3-manylinux_2_28_x86_64.{kind}.whl").write_bytes(b"")
    (folder / "source.json").write_text(json.dumps(
        {"head": head, "features": features if features is not None else {"gate": "gate", "release": None}}))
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
    assert runner._obtain_wheels("3.12.13", "") == given


@pytest.mark.parametrize(("make", "complaint"), [
    (lambda tmp: _wheels(tmp, head="b" * 40), "built at bbbb"),
    (lambda tmp: _wheels(tmp, features={"gate": None, "release": None}), "built with features"),
    (lambda tmp: tmp, "no readable source.json"),
])
def test_wheels_of_another_build_are_refused(tmp_path, monkeypatch, clean_tree, make, complaint) -> None:
    monkeypatch.setenv(runner.WHEELS_FROM_ENV, str(make(tmp_path)))
    with pytest.raises(SystemExit, match=complaint):
        runner._given_wheels()


def test_two_wheels_of_one_kind_are_refused(tmp_path, monkeypatch, clean_tree) -> None:
    folder = _wheels(tmp_path)
    (folder / "gate" / "other.whl").write_bytes(b"")
    monkeypatch.setenv(runner.WHEELS_FROM_ENV, str(folder))
    with pytest.raises(SystemExit, match="2 wheels in gate/"):
        runner._given_wheels()


def test_a_tree_that_is_not_its_commit_takes_no_wheels(tmp_path, monkeypatch) -> None:
    monkeypatch.setattr(runner, "_tree_state", lambda: (HEAD, ["?? stray.txt"]))
    monkeypatch.setenv(runner.WHEELS_FROM_ENV, str(_wheels(tmp_path)))
    with pytest.raises(SystemExit, match="the tree is not its commit"):
        runner._given_wheels()
