# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The CI workflows are checked on the machine (``export/scripts/check_workflow.py``),
since they only run on GitHub: the real files have no problems, and the check
finds each way a workflow can stop calling what this repository has, fail
softly, or publish."""
from __future__ import annotations

import re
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
PLATFORMS = check_workflow.PLATFORMS


def _drift(path: Path, old: str, new: str) -> list[str]:
    assert old in TEXTS[path], f"the test's anchor {old!r} is not in {path}"
    return check_workflow.check({**TEXTS, path: TEXTS[path].replace(old, new, 1)})


def test_the_workflows_call_what_the_repository_has() -> None:
    assert check_workflow.check(TEXTS) == []


SELF = "    runs-on: [self-hosted, linux, x64, protocore-rust]\n"


@pytest.mark.parametrize(("path", "old", "new", "complaint"), [
    (GATE, 'scripts/gate_ci.sh --matrix "$PYTHON"', 'scripts/gate_cix.sh --matrix "$PYTHON"', "--matrix"),
    (GATE, 'python: ["3.12.13", "3.13.12", "3.15.2"]', 'python: ["3.12.13"]', "reference_env.toml's matrix"),
    (GATE, "fail-fast: false", "fail-fast: true", "fail-fast"),
    (GATE, "scripts/gate_ci.sh rust,checks,upstream,bench", "scripts/gate_ci.sh rust,upstream,bench",
     "every group"),
    (GATE, "scripts/gate_ci.sh rust,checks,upstream,bench", "scripts/gate_ci.sh lint,rust,checks,upstream,bench",
     "none twice"),
    (GATE, "run: scripts/gate_ci.sh lint\n", "run: scripts/gate_ci.sh rust\n", "lint steps"),
    (GATE, "scripts/gate_ci.sh --debug", "scripts/gate_ci.sh lint", "debug wheels"),
    (GATE, "    needs: [approve, wheels]\n    if: \"!cancelled() && needs.wheels.result == 'success'\"\n" + SELF
     + "    timeout-minutes: 90", "    needs: [approve]\n    if: \"!cancelled() && needs.wheels.result == "
     "'success'\"\n" + SELF + "    timeout-minutes: 90", "matrix job does not wait for the wheels"),
    (GATE, "      GATE_WHEELS_FROM: /w/in/wheels\n", "", "GATE_WHEELS_FROM"),
    (GATE, '--pythons "3.12.13 3.13.12 3.14.3 3.15.2"', '--pythons "3.12.13"', "golden checks"),
    (GATE, "cargo fetch --locked &&", "cargo fetch &&", "fetch the crates"),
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
    (GATE, "$p' \"$GATE_CI_TARGET/gate/bench.log\"", "$p' \"$GATE_CI_TARGET/gate/benchmark.log\"", "bench summary"),
    # The self-hosted runner: approval, isolation, the trust class.
    (GATE, "    environment: self-hosted-pr\n", "", "reviewer of the environment self-hosted-pr"),
    (GATE, "*,required_reviewers,*)", "*,branch_policy,*)", "failing closed"),
    (GATE, "      && needs.approve.result == 'success')\n    uses:", "      || true)\n    uses:", "nobody approved"),
    (GATE, "  debug:\n    name: debug wheels (a part of the pin's suite)\n    needs: approve\n",
     "  debug:\n    name: debug wheels (a part of the pin's suite)\n    needs: pr-review\n", "wait for the approve"),
    (GATE, "GATE_CI_CLASS: ${{ github.event_name == 'pull_request' && 'pr' || 'trusted' }}",
     "GATE_CI_CLASS: trusted", "GATE_CI_CLASS"),
    (GATE, "    timeout-minutes: 150\n    env:\n      CARGO_BUILD_JOBS: \"4\"\n      GATE_WHEELS_FROM",
     "    timeout-minutes: 150\n    container: quay.io/pypa/manylinux_2_28_x86_64\n    env:\n"
     "      CARGO_BUILD_JOBS: \"4\"\n      GATE_WHEELS_FROM", "uses container:"),
    (GATE, "        run: >-\n          scripts/gate_container.sh --slot gate",
     "        run: >-\n          cargo fetch --locked; scripts/gate_container.sh --slot gate", "runs 'cargo' on the machine"),
    (GATE, "          scripts/gate_container.sh --slot \"matrix-${PYTHON//./}\" --tools \"uv python\" --pythons \"$PYTHON\"\n"
           "          --in wheels=\"$RUNNER_TEMP/ci-wheels\" -- scripts/gate_ci.sh --matrix \"$PYTHON\"",
     "          scripts/gate_ci.sh --matrix \"$PYTHON\" --in wheels=\"$RUNNER_TEMP/ci-wheels\"",
     "runs 'scripts/gate_ci.sh' on the machine"),
    (GATE, "--slot \"matrix-${PYTHON//./}\"", "--slot matrix", "shares its slot"),
    (GATE, "        if: steps.kept.outputs.found != 'true'\n        uses: actions/download-artifact",
     "        uses: actions/download-artifact", "from this machine first"),
    (GATE, "      - name: The wheels of this commit, from this machine\n        id: kept\n",
     "      - name: The wheels of this commit, from this machine\n        id: elsewhere\n", "from this machine first"),
    (GATE, "          path: protocore-rust\n          fetch-depth: 0\n      - name: Checkout the upstream core\n"
           "        # export/UPSTREAM",
     "          path: protocore-rust\n          fetch-depth: 0\n          clean: false\n"
     "      - name: Checkout the upstream core\n        # export/UPSTREAM", "clean: false"),
    (GATE, "GATE_DOCKER_ARGS: --memory=20g --memory-swap=20g --cpus=8", "GATE_DOCKER_ARGS: --cpus=8",
     "limits of their own"),
    (WHEELS, "scripts/gate_manylinux.sh \"$@\"", "maturin build --release \"$@\"", "runs 'maturin' on the machine"),
    (WHEELS, "      - name: Sdist\n", "      - name: Tools\n        uses: ./protocore-rust/.github/"
     "actions/setup\n      - name: Sdist\n", "installs tools on the machine"),
    (WHEELS, "              wait \"${pids[$i]}\" || { echo \"::error::the ${names[$i]} wheel was not built\"; status=1; }\n",
     "              wait \"${pids[$i]}\" || true\n", "side by side"),
    (WHEELS, "                  set -o pipefail\n", "", "side by side"),
    (WHEELS, "                      | sed -u \"s/^/[$name] /\"\n              ) &\n",
     "                      | sed -u \"s/^/[$name] /\" &\n              )\n", "side by side"),
    (WHEELS, "          scripts/gate_container.sh --handoff put wheels-aarch64 \"$RUNNER_TEMP/dist/aarch64\"\n", "",
     "keep wheels-aarch64 on the machine"),
    (WHEELS, "      - name: Download\n        if: steps.kept.outputs.found != 'true'\n",
     "      - name: Download\n", "from this machine first"),
    (WHEELS, "gate_manifest.py write /w/out/dist/x86_64", "gate_manifest.py verify /w/out/dist/x86_64", "manifest"),
    (WHEELS, "\"$RUNNER_TEMP/dist/aarch64/release\" --arch aarch64", "\"$RUNNER_TEMP/dist/aarch64/release\" --arch x86_64",
     "--arch aarch64"),
    (WHEELS, "build \"x86_64 release\" \"$RUNNER_TEMP/dist/x86_64/release\" --arch x86_64\n",
     "build \"x86_64 release\" \"$RUNNER_TEMP/dist/x86_64/release\" --arch aarch64\n", "--arch x86_64"),
    (WHEELS, "python: [cp312, cp313, cp314, cp315]", "python: [cp312]", "cp312, cp313, cp314 and cp315"),
    (WHEELS, "scripts/gate_manylinux.sh --sdist", "true --sdist", "no sdist"),
    (WHEELS, "GATE_DOCKER_ARGS: --memory=16g", "GATE_DOCKER_ARGS: --cpus=1 --x=16g", "limits of their own"),
    (WHEELS, "GATE_CI_CLASS: ${{ github.event_name == 'pull_request' && 'pr' || 'trusted' }}",
     "GATE_CI_CLASS: pr", "GATE_CI_CLASS"),
    (RELEASE, "tags: [\"v*\"]", "branches: [main]", "tag v*"),
    (RELEASE, "    steps:\n", "    steps:\n      - name: Publish\n        run: twine upload release/*\n", "publishes"),
    (RELEASE, "permissions:\n  contents: read", "permissions:\n  contents: write", "permissions"),
    (RELEASE, 'pythons: "3.12.13"', 'pythons: "3.12"', "not in reference_env.toml"),
    (RELEASE, "python3 protocore-rust/export/scripts/gate_manifest.py verify \"built/wheels-$arch\"",
     "true \"built/wheels-$arch\"", "manifest"),
    (RELEASE, "run: scripts/gate_migration_recipe.sh ../built/wheels-x86_64/release/*.whl",
     "run: true ../built/wheels-x86_64/release/*.whl", "recipes of docs/migration.md"),
    (RELEASE, "needs: wheels\n    runs-on: ubuntu-24.04\n    timeout-minutes: 20",
     "needs: version\n    runs-on: ubuntu-24.04\n    timeout-minutes: 20", "recipes of docs/migration.md"),
    (RELEASE, "    needs: [wheels, platforms, recipe]", "    needs: [wheels, platforms]",
     "collected before the recipes of docs/migration.md"),
    (SETUP, "GATE_TOOLS=\"$tools\" scripts/gate_tools.sh",
     "GATE_TOOLS=\"$tools\" scripts/gate_tools.sh\n        uv tool install \"maturin==1.14.0\"", "installed by a workflow"),
    # The hosted platforms and the Release of a tag.
    (PLATFORMS, "            runner: macos-15-intel\n    defaults", "            runner: macos-15\n    defaults",
     "does not run on"),
    (PLATFORMS, "          - platform: win_amd64\n            runner: windows-2025\n          - platform: macosx_11_0_arm64\n"
     "            runner: macos-15\n          - platform: macosx_10_12_x86_64\n            runner: macos-15-intel\n"
     "    defaults:\n      run:\n        shell: bash\n        working-directory: protocore-rust\n    steps:\n"
     "      - name: Checkout\n        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n"
     "        with:\n          path: protocore-rust\n      - name: Tools",
     "          - platform: win_amd64\n            runner: windows-2025\n          - platform: macosx_11_0_arm64\n"
     "            runner: macos-15\n"
     "    defaults:\n      run:\n        shell: bash\n        working-directory: protocore-rust\n    steps:\n"
     "      - name: Checkout\n        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n"
     "        with:\n          path: protocore-rust\n      - name: Tools", "does not run on"),
    (PLATFORMS, '        run: scripts/gate_platform.sh build "$PLATFORM" "$RUNNER_TEMP/dist" gate\n',
     "        run: \"true\"\n", "gate's wheel"),
    (PLATFORMS, 'python: ["3.12.13", "3.13.12", "3.14.3", "3.15.2"]', 'python: ["3.14.3"]', "every interpreter"),
    (PLATFORMS, "          repository: anchor-inference/protocore\n", "          repository: someone/protocore\n",
     "pinned upstream core"),
    (PLATFORMS, "  workflow_dispatch:\n", "  workflow_dispatch:\n  pull_request:\n", "started by hand only"),
    (PLATFORMS, "permissions:\n  contents: read", "permissions:\n  contents: write", "permissions"),
    (PLATFORMS, '        run: scripts/gate_platform.sh build "$PLATFORM" "$RUNNER_TEMP/dist" gate\n',
     '        run: gh release upload v1 x.whl\n', "writes a GitHub Release"),
    (RELEASE, "    needs: [wheels, platforms, recipe]", "    needs: [wheels, recipe]", "every platform"),
    (RELEASE, "'*-cp312-abi3-win_amd64.whl' ", "", "every platform"),
    (RELEASE, "    uses: ./.github/workflows/platforms.yml\n", "    uses: ./.github/workflows/wheels.yml\n",
     "Windows and macOS"),
    (RELEASE, "    needs: collect\n", "    needs: wheels\n", "create the Release of the tag once"),
    (RELEASE, " --verify-tag", "", "create the Release of the tag once"),
    (RELEASE, "    permissions:\n      contents: write\n", "", "create the Release of the tag once"),
    (RELEASE, "      - name: Verify each build against its manifest\n",
     "      - name: Early\n        run: gh release create \"$TAG\" x\n      - name: Verify each build against its manifest\n",
     "writes a GitHub Release"),
    (SETUP, "GATE_TOOLS=\"$tools\" scripts/gate_tools.sh",
     "curl -sSf https://sh.rustup.rs | sh -s -- -y", "unpinned download"),
])
def test_the_check_finds_a_workflow_that_drifted(path: Path, old: str, new: str, complaint: str) -> None:
    problems = _drift(path, old, new)
    assert any(complaint in problem for problem in problems), problems


def test_a_script_that_cannot_run_is_found(tmp_path: Path) -> None:
    for relative in ("scripts/gate.sh", "scripts/gate_ci.sh", "scripts/gate_matrix.sh", "scripts/gate_manylinux.sh",
                     "scripts/gate_wheel_smoke.sh", "export/scripts/gate_wheel_smoke.py", "bench/bench_gate.py",
                     "scripts/gate_platform.sh", "export/scripts/gate_platform_smoke.py",
                     "scripts/gate_container.sh", "scripts/gate_tools.sh", "scripts/gate_pins.sh",
                     "scripts/gate_debug.sh", "export/scripts/gate_manifest.py", "scripts/gate_migration_recipe.sh",
                     "docs/migration.md",
                     "export/scripts/run_upstream_tests.py", "export/UPSTREAM", "rust-toolchain.toml", "Cargo.lock",
                     "pyproject.toml", "deny.toml", "crates/protocore-py/Cargo.toml",
                     "export/gate/reference_env.toml", "export/gate/build_tools.lock"):
        target = tmp_path / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / relative, target)
    assert check_workflow.check(TEXTS, tmp_path) == []
    if sys.platform != "win32":  # a Windows file has no executable bit to take away
        (tmp_path / "scripts" / "gate_ci.sh").chmod(0o644)
        assert any("not executable" in p for p in check_workflow.check(TEXTS, tmp_path))
    (tmp_path / "deny.toml").unlink()
    assert any("cargo deny" in p for p in check_workflow.check(TEXTS, tmp_path))


@pytest.mark.parametrize(("old", "new", "complaint"), [
    ("GATE_IMAGE_X86_64=quay.io/pypa/manylinux_2_28_x86_64@sha256:", "GATE_IMAGE_X86_64=quay.io/pypa/"
     "manylinux_2_28_x86_64:latest #", "GATE_IMAGE_X86_64 is not an image by digest"),
    ("GATE_UV_VERSION=", "GATE_UV_VERSION=9", "is not reference_env.toml's"),
    ("GATE_RUSTUP_SHA256_X86_64=", "GATE_RUSTUP_SHA256_X86_64=x", "GATE_RUSTUP_SHA256_X86_64 is not a sha256"),
    ("GATE_NIGHTLY=nightly-", "GATE_NIGHTLY=nightly #", "dated nightly"),
])
def test_the_check_finds_a_pin_that_moved(tmp_path: Path, old: str, new: str, complaint: str) -> None:
    shutil.copytree(ROOT, tmp_path / "repo", ignore=shutil.ignore_patterns("target", ".git", "export/pinned",
                                                                             "__pycache__", "fuzz", "crates"))
    for relative in ("crates/protocore-py/Cargo.toml",):
        (tmp_path / "repo" / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / relative, tmp_path / "repo" / relative)
    pins = tmp_path / "repo" / "scripts" / "gate_pins.sh"
    text = pins.read_text(encoding="utf-8")
    assert old in text
    pins.write_text(text.replace(old, new, 1), encoding="utf-8")
    problems = check_workflow.check(TEXTS, tmp_path / "repo")
    assert any(complaint in p for p in problems), problems


def _repo_copy(tmp_path: Path) -> Path:
    shutil.copytree(ROOT, tmp_path / "repo", ignore=shutil.ignore_patterns("target", ".git", "export/pinned",
                                                                             "__pycache__", "fuzz", "crates"))
    (tmp_path / "repo" / "crates" / "protocore-py").mkdir(parents=True)
    shutil.copy2(ROOT / "crates/protocore-py/Cargo.toml", tmp_path / "repo" / "crates/protocore-py/Cargo.toml")
    return tmp_path / "repo"


def _edit(path: Path, change) -> None:
    path.write_text(change(path.read_text(encoding="utf-8")), encoding="utf-8")


def _maturin_pin() -> str:
    return next(line for line in (ROOT / "scripts/gate_pins.sh").read_text(encoding="utf-8").splitlines()
                if line.startswith("GATE_MATURIN_VERSION="))


@pytest.mark.parametrize(("file", "change", "complaint"), [
    ("scripts/gate_pins.sh", lambda t: t.replace(_maturin_pin(), "GATE_MATURIN_VERSION=1.15.1"),
     "not the version of export/gate/build_tools.lock"),
    ("scripts/gate_pins.sh", lambda t: t.replace("GATE_AUDITWHEEL_VERSION=", "GATE_AUDITWHEEL_VERSION=0.0.1 #"),
     "auditwheel is not one fixed version"),
    # A file of a package with its sha256 taken away, and a package with none at all.
    ("export/gate/build_tools.lock",
     lambda t: re.sub(r"(maturin==[^\n]*\\\n)(    --hash=sha256:[0-9a-f]{64} \\\n)+", r"\1    # via x\n", t, count=1),
     "build_tools.lock"),
    ("export/gate/build_tools.lock", lambda t: t.replace("packaging==", "packaging>=", 1),
     "without a pinned version and sha256"),
    ("export/gate/build_tools.lock", lambda t: t + "wheel==0.45.1\n", "without a pinned version and sha256"),
    ("scripts/gate_tools.sh", lambda t: t.replace("--require-hashes --no-build export/gate/build_tools.lock",
                                                    "export/gate/build_tools.lock"),
     "not installed by hash"),
    ("scripts/gate_tools.sh", lambda t: t + '\nuv tool install -q --force "maturin==$GATE_MATURIN_VERSION"\n',
     "not installed by hash"),
])
def test_the_check_finds_maturin_or_auditwheel_not_held_by_hash(tmp_path: Path, file: str, change, complaint: str) -> None:
    repo = _repo_copy(tmp_path)
    _edit(repo / file, change)
    problems = check_workflow.check(TEXTS, repo)
    assert any(complaint in p for p in problems), problems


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


@pytest.mark.skipif(sys.platform == "win32", reason="runs the gate's shell script")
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
