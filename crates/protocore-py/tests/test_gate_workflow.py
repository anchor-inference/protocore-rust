# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``.github/workflows/gate.yml`` is checked on the machine (``export/scripts/check_workflow.py``),
since it only runs on GitHub: the real workflow has no problems, and the check
finds each way a workflow can stop calling what this repository has."""
from __future__ import annotations

import sys
from pathlib import Path

import pytest

pytest.importorskip("yaml")

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "export" / "scripts"))

import check_workflow  # noqa: E402

TEXT = (ROOT / check_workflow.WORKFLOW).read_text(encoding="utf-8")


def test_the_workflow_calls_what_the_repository_has() -> None:
    assert check_workflow.check(TEXT) == []


@pytest.mark.parametrize(("old", "new", "complaint"), [
    ("scripts/gate_matrix.sh", "scripts/gate_matrices.sh", "does not exist"),
    ('python: ["3.12.13", "3.13.12", "3.14.3"]', 'python: ["3.12.13", "3.13.12"]', "is not reference_env.toml's"),
    ("fail-fast: false", "fail-fast: true", "fail-fast"),
    ("GATE_LOG_DIR=target/gate", "GATE_LOG_DIR=target/logs", "GATE_LOG_DIR"),
    ("target/gate/bench.log", "target/gate/benchmark.log", "bench step"),
    ("protocore-rust/target/gate/bench.json", "protocore-rust/target/gate/bench-x.json", "nothing in the gate writes"),
    ('"$HOME/.local/bin/uv" tool install "maturin==1.15.0"', '"$HOME/.local/bin/uv" tool install maturin', "maturin"),
    ("          fetch-depth: 0\n\n      - name: Tools", "          fetch-depth: 1\n\n      - name: Tools", "shallow"),
    ('["uv"]', '["uvx"]', "reference_env.toml['uvx']"),
    ('3) echo "::warning::gate RED', '4) echo "::warning::gate RED', "exit status 3"),
    ("    steps:\n", "    steps:\n      - name: Soft\n        continue-on-error: true\n        run: \"true\"\n",
     "may fail without failing the job"),
])
def test_the_check_finds_a_workflow_that_drifted(old: str, new: str, complaint: str) -> None:
    assert old in TEXT, f"the test's anchor {old!r} is not in the workflow"
    problems = check_workflow.check(TEXT.replace(old, new))
    assert any(complaint in problem for problem in problems), problems


def test_a_script_that_cannot_run_is_found(tmp_path: Path) -> None:
    import shutil

    for relative in ("scripts/gate.sh", "scripts/gate_matrix.sh", "export/UPSTREAM", "rust-toolchain.toml",
                     "Cargo.lock", "export/gate/reference_env.toml", "export/scripts/run_upstream_tests.py",
                     "bench/bench_gate.py"):
        target = tmp_path / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / relative, target)
    assert check_workflow.check(TEXT, tmp_path) == []
    (tmp_path / "scripts" / "gate.sh").chmod(0o644)
    assert any("not executable" in p for p in check_workflow.check(TEXT, tmp_path))
    (tmp_path / "rust-toolchain.toml").unlink()
    assert any("rust-toolchain.toml" in p for p in check_workflow.check(TEXT, tmp_path))
