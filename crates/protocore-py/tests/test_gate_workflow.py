# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The CI workflows are checked on the machine (``export/scripts/check_workflow.py``),
since they only run on GitHub: the real files have no problems, and the check
finds each way a workflow can stop calling what this repository has, fail
softly, or publish."""
from __future__ import annotations

import shutil
import subprocess
import sys
from pathlib import Path

import pytest

pytest.importorskip("yaml")

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "export" / "scripts"))

import check_workflow  # noqa: E402

TEXTS = {path: (ROOT / path).read_text(encoding="utf-8") for path in check_workflow.FILES}
GATE, WHEELS, RELEASE, SETUP = check_workflow.WORKFLOW, check_workflow.WHEELS, check_workflow.RELEASE, \
    check_workflow.SETUP


def _drift(path: Path, old: str, new: str) -> list[str]:
    assert old in TEXTS[path], f"the test's anchor {old!r} is not in {path}"
    return check_workflow.check({**TEXTS, path: TEXTS[path].replace(old, new, 1)})


def test_the_workflows_call_what_the_repository_has() -> None:
    assert check_workflow.check(TEXTS) == []


@pytest.mark.parametrize(("path", "old", "new", "complaint"), [
    (GATE, 'scripts/gate_ci.sh --matrix "$PYTHON"', 'scripts/gate_cix.sh --matrix "$PYTHON"', "--matrix"),
    (GATE, 'python: ["3.13.12", "3.14.3"]', 'python: ["3.13.12"]', "reference_env.toml's matrix"),
    (GATE, "fail-fast: false", "fail-fast: true", "fail-fast"),
    (GATE, "scripts/gate_ci.sh lint,rust,checks,upstream,bench", "scripts/gate_ci.sh lint,rust,upstream,bench",
     "every group"),
    (GATE, "run: scripts/gate_ci.sh lint\n", "run: scripts/gate_ci.sh rust\n", "lint steps"),
    (GATE, "    needs: wheels\n    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo"
           ".full_name == github.repository\n    runs-on: [self-hosted, linux, x64, protocore-rust]\n"
           "    timeout-minutes: 90",
     "    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo"
     ".full_name == github.repository\n    runs-on: [self-hosted, linux, x64, protocore-rust]\n"
     "    timeout-minutes: 90", "matrix job does not wait"),
    (GATE, "      GATE_WHEELS_FROM: target/ci-wheels\n    steps:", "    steps:", "GATE_WHEELS_FROM"),
    (GATE, 'pythons: "3.12.13 3.13.12 3.14.3"', 'pythons: "3.12.13"', "golden checks"),
    (GATE, "run: cargo fetch --locked", "run: cargo fetch", "fetch the crates"),
    (GATE, "run: cargo deny --locked check", "run: cargo deny check licenses", "cargo deny"),
    (GATE, "          path: protocore\n          fetch-depth: 0", "          path: protocore\n          fetch-depth: 1",
     "shallow"),
    (GATE, "    timeout-minutes: 150\n", "", "no timeout-minutes"),
    (GATE, "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1", "actions/checkout@v7", "not pinned"),
    (GATE, "    steps:\n", "    steps:\n      - name: Soft\n        continue-on-error: true\n        run: \"true\"\n",
     "may fail without failing the job"),
    (GATE, "  matrix:\n", "  matrix:\n    continue-on-error: true\n", "may fail without failing the workflow"),
    (GATE, "      gate-wheel: true", "      gate-wheel: false", "gate's wheel"),
    (GATE, "  contents: read", "  contents: write", "permissions"),
    (GATE, "    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == "
           "github.repository\n    runs-on: ubuntu-24.04", "    runs-on: ubuntu-24.04", "from a fork"),
    (GATE, "    runs-on: ubuntu-24.04", "    runs-on: [self-hosted, linux, x64, protocore-rust]", "hosted runner"),
    (GATE, "    timeout-minutes: 150\n    env:", "    timeout-minutes: 150\n    runs-on: ubuntu-24.04\n    env:",
     "self-hosted runner"),
    (GATE, "          fetch-depth: 0\n          clean: false", "          fetch-depth: 0", "clean: false"),
    (GATE, "$p' target/gate/bench.log", "$p' target/gate/benchmark.log", "bench summary"),
    (WHEELS, "scripts/gate_manylinux.sh --arch aarch64", "scripts/gate_manylinux.sh --arch x86_64", "--arch aarch64"),
    (WHEELS, "python: [cp312, cp313, cp314]", "python: [cp312]", "cp312, cp313 and cp314"),
    (WHEELS, "maturin sdist --out", "true --out", "no sdist"),
    (WHEELS, 'MATURIN_VERSION: "1.15.0"', 'MATURIN_VERSION: "1.14.0"', "one fixed version"),
    (WHEELS, "GATE_DOCKER_ARGS: --memory=16g", "GATE_DOCKER_ARGS: --cpus=1 --x=16g", "limits of their own"),
    (RELEASE, "tags: [\"v*\"]", "branches: [main]", "tag v*"),
    (RELEASE, "    steps:\n", "    steps:\n      - name: Publish\n        run: twine upload release/*\n", "publishes"),
    (RELEASE, "permissions:\n  contents: read", "permissions:\n  contents: write", "permissions"),
    (SETUP, '"maturin==1.15.0"', '"maturin"', "one fixed version"),
])
def test_the_check_finds_a_workflow_that_drifted(path: Path, old: str, new: str, complaint: str) -> None:
    problems = _drift(path, old, new)
    assert any(complaint in problem for problem in problems), problems


def test_a_script_that_cannot_run_is_found(tmp_path: Path) -> None:
    for relative in ("scripts/gate.sh", "scripts/gate_ci.sh", "scripts/gate_matrix.sh", "scripts/gate_manylinux.sh",
                     "scripts/gate_wheel_smoke.sh", "export/scripts/gate_wheel_smoke.py", "bench/bench_gate.py",
                     "export/scripts/run_upstream_tests.py", "export/UPSTREAM", "rust-toolchain.toml", "Cargo.lock",
                     "pyproject.toml", "deny.toml", "crates/protocore-py/Cargo.toml",
                     "export/gate/reference_env.toml"):
        target = tmp_path / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / relative, target)
    assert check_workflow.check(TEXTS, tmp_path) == []
    (tmp_path / "scripts" / "gate_ci.sh").chmod(0o644)
    assert any("not executable" in p for p in check_workflow.check(TEXTS, tmp_path))
    (tmp_path / "deny.toml").unlink()
    assert any("cargo deny" in p for p in check_workflow.check(TEXTS, tmp_path))


def _gate_ci(tmp_path: Path, exit_status: int) -> subprocess.CompletedProcess:
    """scripts/gate_ci.sh in a copy of the repository whose gate.sh exits with ``exit_status``."""
    (tmp_path / "scripts").mkdir()
    shutil.copy2(ROOT / "scripts" / "gate_ci.sh", tmp_path / "scripts" / "gate_ci.sh")
    fake = tmp_path / "scripts" / "gate.sh"
    fake.write_text(f'#!/usr/bin/env bash\necho "== gate =="\necho "steps $GATE_STEPS"\nexit {exit_status}\n',
                    encoding="utf-8")
    fake.chmod(0o755)
    summary = tmp_path / "summary.md"
    return subprocess.run([str(tmp_path / "scripts" / "gate_ci.sh"), "lint"], capture_output=True, text=True,
                          env={"PATH": "/usr/bin:/bin", "GITHUB_STEP_SUMMARY": str(summary)})


@pytest.mark.parametrize(("status", "job", "line"), [
    (0, 0, "gate PASS"), (3, 0, "::warning::gate RED, honest (lint)"), (1, 1, "::error::gate FAIL (lint, exit 1)"),
    (2, 1, "::error::gate FAIL (lint, exit 2)"),
])
def test_gate_ci_maps_the_exit_status_as_the_gate_defines_it(tmp_path: Path, status: int, job: int,
                                                             line: str) -> None:
    done = _gate_ci(tmp_path, status)
    assert done.returncode == job, done.stdout + done.stderr
    assert line in done.stdout
    assert "steps lint" in done.stdout
    assert f"## gate lint (exit {status})" in (tmp_path / "summary.md").read_text(encoding="utf-8")
