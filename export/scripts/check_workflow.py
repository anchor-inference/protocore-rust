#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The CI workflows checked on this machine, since they only run on GitHub.

    check_workflow.py            # exit 0: no problems; 1: the problems are listed

``.github/workflows/gate.yml`` (the gate, cut into jobs), ``wheels.yml`` (the
manylinux wheels and their smoke, called by both), ``release.yml`` (a tag) and
the composite action ``.github/actions/setup``. Static checks:

* every file parses; the gate runs on pull requests and pushes to main, the
  release on tags ``v*``; every workflow's permissions are ``contents: read``;
* nothing may fail softly: no ``continue-on-error`` on a job or a step, every
  matrix is ``fail-fast: false``, every job has a ``timeout-minutes``;
* every action outside the repository is pinned to a commit (40 hex digits);
* the gate jobs together run every group of ``scripts/gate.sh``
  (``ALL_STEPS``) through ``scripts/gate_ci.sh``, which maps the exit status
  0 / 3 / anything else as the gate defines it, and the upstream job's matrix
  is ``reference_env.toml``'s ``python`` and ``matrix`` (the matrix versions
  through ``gate_ci.sh --matrix``);
* the jobs that run the suite or the benchmark take the wheels job's wheels
  (``needs: wheels``, ``GATE_WHEELS_FROM``), and the bench job makes its venvs
  with ``gate_bench_env.py``; the checks job installs every interpreter the
  golden checks answer on and fetches the crates ``third_party`` reads offline;
* the upstream core is checked out at ``protocore`` with its history, where
  ``export/UPSTREAM``'s path expects it; the files, keys and scripts the steps
  name exist (and the scripts are executable); maturin is installed at one
  fixed version, the same in the action and in wheels.yml;
* wheels.yml builds manylinux_2_28 for x86_64 and aarch64 and smoke-tests
  every wheel on cp312, cp313 and cp314 with ``gate_wheel_smoke.py``;
* the release builds and keeps artifacts and publishes nothing (no package
  index upload, no ``maturin publish``, no write permission).

Without PyYAML the check says so; it passes on a developer's machine, but on
the CI (``CI`` set) a check that cannot run is a failure.
"""
from __future__ import annotations

import os
import re
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = Path(".github") / "workflows"
WORKFLOW = WORKFLOWS / "gate.yml"
WHEELS = WORKFLOWS / "wheels.yml"
RELEASE = WORKFLOWS / "release.yml"
SETUP = Path(".github") / "actions" / "setup" / "action.yml"
FILES = (WORKFLOW, WHEELS, RELEASE, SETUP)

#: The jobs of gate.yml and what each must run.
GATE_JOBS = ("lint", "rust", "checks", "wheels", "upstream", "bench")
_PINNED = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}$")
_PUBLISH = re.compile(r"pypa/gh-action-pypi-publish|twine|maturin publish|maturin upload|command:\s*(publish|upload)"
                      r"|PYPI_|action-gh-release|gh release (create|upload)", re.I)


def _on(workflow: dict) -> dict:
    # PyYAML reads the key ``on`` as the boolean True.
    return workflow.get("on", workflow.get(True)) or {}


def _steps(job: dict) -> list[dict]:
    return job.get("steps") or []


def _commands(job: dict) -> str:
    return "\n".join(step.get("run", "") for step in _steps(job))


def check(texts: dict[Path, str], root: Path = REPO_ROOT) -> list[str]:
    """The problems of the workflow files ``texts`` (path -> text) against the repository at ``root``."""
    import yaml

    problems: list[str] = []
    docs: dict[Path, dict] = {}
    for path in FILES:
        try:
            doc = yaml.safe_load(texts[path])
        except KeyError:
            problems.append(f"{path} is missing")
            continue
        except yaml.YAMLError as error:
            problems.append(f"{path} does not parse: {error}")
            continue
        if not isinstance(doc, dict):
            problems.append(f"{path} is not a mapping")
            continue
        docs[path] = doc
    if problems:
        return problems

    def read(relative: str) -> str:
        return (root / relative).read_text(encoding="utf-8")

    gate, wheels, release, setup = (docs[p] for p in FILES)

    # --- triggers and permissions ---------------------------------------------
    triggers = _on(gate)
    if set(triggers) != {"pull_request", "push"} or (triggers.get("push") or {}).get("branches") != ["main"]:
        problems.append("gate.yml: the triggers are not pull_request and push to main")
    if set(_on(wheels)) != {"workflow_call"}:
        problems.append("wheels.yml: it is not a reusable workflow (on: workflow_call only)")
    if set(_on(release)) != {"push"} or (_on(release).get("push") or {}).get("tags") != ["v*"] \
            or "branches" in (_on(release).get("push") or {}):
        problems.append("release.yml: the trigger is not a push of a tag v*")
    for path, doc in ((WORKFLOW, gate), (WHEELS, wheels), (RELEASE, release)):
        if doc.get("permissions") != {"contents": "read"}:
            problems.append(f"{path.name}: permissions are not contents: read")

    # --- nothing fails softly; actions are pinned ---------------------------------
    all_steps: list[tuple[str, dict]] = []
    for path, doc in ((WORKFLOW, gate), (WHEELS, wheels), (RELEASE, release)):
        for name, job in (doc.get("jobs") or {}).items():
            where = f"{path.name}: job {name}"
            if "continue-on-error" in job:
                problems.append(f"{where} may fail without failing the workflow")
            strategy = job.get("strategy")
            if strategy is not None and strategy.get("fail-fast") is not False:
                problems.append(f"{where}: strategy.fail-fast is not false: one leg would hide the others")
            if "uses" in job:
                if not str(job["uses"]).startswith("./.github/workflows/"):
                    problems.append(f"{where} calls a workflow outside this repository: {job['uses']}")
                continue
            if "timeout-minutes" not in job:
                problems.append(f"{where} has no timeout-minutes")
            all_steps += [(where, step) for step in _steps(job)]
    all_steps += [(f"{SETUP}", step) for step in (setup.get("runs") or {}).get("steps") or []]
    for where, step in all_steps:
        name = step.get("name", step.get("uses", "?"))
        if ("run" in step) == ("uses" in step):
            problems.append(f"{where}: step {name!r} is not exactly one of a command and an action")
        if "continue-on-error" in step:
            problems.append(f"{where}: step {name!r} may fail without failing the job")
        uses = str(step.get("uses", ""))
        if uses and not uses.startswith("./") and not _PINNED.match(uses):
            problems.append(f"{where}: step {name!r} uses {uses}, not pinned to a commit")
    for path in FILES:
        if _PUBLISH.search(texts[path]):
            problems.append(f"{path.name}: publishes ({_PUBLISH.search(texts[path]).group(0)!r}); the workflows "
                            "build and keep artifacts only")
    if (setup.get("runs") or {}).get("using") != "composite":
        problems.append(f"{SETUP}: not a composite action")

    # --- the gate's jobs ----------------------------------------------------------
    jobs = gate.get("jobs") or {}
    missing = [j for j in GATE_JOBS if j not in jobs]
    if missing:
        problems.append(f"gate.yml: no job {', '.join(missing)}")
        return problems
    gate_sh, ci_sh = read("scripts/gate.sh"), read("scripts/gate_ci.sh")
    all_steps_line = re.search(r'^ALL_STEPS="([a-z,]+)"$', gate_sh, re.M)
    groups = all_steps_line.group(1).split(",") if all_steps_line else []
    if not groups:
        problems.append("scripts/gate.sh has no ALL_STEPS line")
    ran: set[str] = set()
    for name, job in jobs.items():
        for match in re.finditer(r"scripts/gate_ci\.sh +([a-z,]+)", _commands(job)):
            ran.update(match.group(1).split(","))
    for group in groups:
        if group not in ran:
            problems.append(f"gate.yml: no job runs the gate's {group} steps (scripts/gate_ci.sh {group})")
    for group in sorted(ran - set(groups)):
        problems.append(f"gate.yml: a job runs scripts/gate_ci.sh {group}, which is not a group of scripts/gate.sh")
    if "scripts/gate_ci.sh --matrix" not in _commands(jobs["upstream"]):
        problems.append("gate.yml: the upstream job does not run the matrix versions (scripts/gate_ci.sh --matrix)")
    for code, line in (("0", r'echo "gate PASS"'), ("3", r'echo "::warning::gate RED'),
                       ("*", r'echo "::error::gate FAIL')):
        if not re.search(rf"^\s+{re.escape(code)}\) {line}", ci_sh, re.M):
            problems.append(f"scripts/gate_ci.sh: the exit status {code} is not mapped as the gate defines it")
    if not re.search(r"^\s+3\) echo [^\n]*;;$", ci_sh, re.M) or not re.search(r"^exit 0$", ci_sh, re.M):
        problems.append("scripts/gate_ci.sh: a RED run does not end the job green")
    for status in ("exit 0", "exit 1", "exit 3"):
        if status not in gate_sh:
            problems.append(f"scripts/gate.sh has no {status}")
    if "GATE_LOG_DIR=target/gate" not in ci_sh or "GATE_LOG_DIR" not in gate_sh \
            or "GATE_LOG_DIR" not in read("scripts/gate_matrix.sh"):
        problems.append("GATE_LOG_DIR is not what the gate scripts read")
    if not re.search(r'^echo "== gate =="$', gate_sh, re.M) or "== gate matrix ==" not in read("scripts/gate_matrix.sh") \
            or "== gate ==" not in ci_sh or "== gate matrix ==" not in ci_sh:
        problems.append("scripts/gate_ci.sh cuts a block the gate scripts do not print")
    if (gate.get("env") or {}).get("GIT_NO_REPLACE_OBJECTS") != "1" or "GIT_NO_REPLACE_OBJECTS" not in gate_sh:
        problems.append("GIT_NO_REPLACE_OBJECTS is not set where the gate reads it")
    for variable, reader in (("GATE_CHECK_JOBS", "export/scripts/_gate_checks.py"),
                             ("GATE_BINDING_JOBS", "export/scripts/run_upstream_tests.py"),
                             ("GATE_SHARDS", "export/scripts/_gate_shards.py"),
                             ("CARGO_BUILD_JOBS", None)):
        if variable in (gate.get("env") or {}) and reader and variable not in read(reader):
            problems.append(f"gate.yml sets {variable}, which {reader} does not read")

    env = tomllib.loads(read("export/gate/reference_env.toml"))
    upstream = jobs["upstream"]
    if (upstream.get("strategy") or {}).get("matrix", {}).get("python") != [env["python"], *env["matrix"]]:
        problems.append(f"gate.yml: the upstream matrix {(upstream.get('strategy') or {}).get('matrix')} is not "
                        f"reference_env.toml's python and matrix {[env['python'], *env['matrix']]}")
    for name in ("upstream", "bench"):
        job = jobs[name]
        needs = job.get("needs")
        if (needs if isinstance(needs, list) else [needs]).count("wheels") != 1:
            problems.append(f"gate.yml: the {name} job does not wait for the wheels job")
        if (job.get("env") or {}).get("GATE_WHEELS_FROM") is None or "GATE_WHEELS_FROM" not in \
                read("export/scripts/run_upstream_tests.py"):
            problems.append(f"gate.yml: the {name} job does not run on the wheels job's wheels (GATE_WHEELS_FROM)")
        if not any(str(s.get("uses", "")).startswith("actions/download-artifact")
                   and (s.get("with") or {}).get("name") == "wheels-x86_64" for s in _steps(job)):
            problems.append(f"gate.yml: the {name} job does not download wheels-x86_64")
    if "export/scripts/gate_bench_env.py" not in _commands(jobs["bench"]):
        problems.append("gate.yml: the bench job does not make its venvs (export/scripts/gate_bench_env.py)")
    if (jobs["wheels"].get("with") or {}).get("gate-wheel") is not True \
            or jobs["wheels"].get("uses") != "./.github/workflows/wheels.yml":
        problems.append("gate.yml: the wheels job is not wheels.yml with the gate's wheel")
    setup_with = {name: next((s.get("with") or {} for s in _steps(job)
                              if s.get("uses") == "./protocore-rust/.github/actions/setup"), None)
                  for name, job in jobs.items() if name != "wheels"}
    for name, given in setup_with.items():
        if given is None:
            problems.append(f"gate.yml: the {name} job does not install the gate's tools (.github/actions/setup)")
    checks_pythons = str((setup_with.get("checks") or {}).get("pythons", "")).split()
    if sorted(checks_pythons) != sorted([env["python"], *env["matrix"]]):
        problems.append(f"gate.yml: the checks job installs {checks_pythons}, the golden checks answer on "
                        f"{[env['python'], *env['matrix']]}")
    if not re.search(r"^\s*cargo fetch --locked\s*$", _commands(jobs["checks"]), re.M):
        problems.append("gate.yml: the checks job does not fetch the crates (third_party reads them offline)")
    if not re.search(r"^\s*cargo deny --locked check\s*$", _commands(jobs["lint"]), re.M) \
            or not (root / "deny.toml").is_file():
        problems.append("gate.yml: the lint job does not run cargo deny on deny.toml")

    # --- files, keys and scripts the steps name --------------------------------------
    commands = "\n".join(step.get("run", "") for _, step in all_steps)
    env_reads = "\n".join(line for line in commands.splitlines() if "reference_env.toml" in line)
    for key in re.findall(r'\)\["(\w+)"\]', env_reads):
        if key not in env:
            problems.append(f"a step reads reference_env.toml[{key!r}], which is not there")
    for script in sorted(set(re.findall(r"\b(?:export/)?scripts/[A-Za-z0-9_./-]+\.(?:sh|py)\b", commands))):
        path = root / script
        if not path.is_file():
            problems.append(f"{script} is run by a step and does not exist")
        elif script.endswith(".sh") and not os.access(path, os.X_OK):
            problems.append(f"{script} is run directly and is not executable")
    for relative in ("export/UPSTREAM", "rust-toolchain.toml", "Cargo.lock", "pyproject.toml"):
        if not (root / relative).is_file():
            problems.append(f"{relative} is read by a step and is not in the repository")
    upstream_file = dict(line.split("=", 1) for line in read("export/UPSTREAM").splitlines()
                         if "=" in line and not line.startswith("#"))
    for name, job in jobs.items():
        checkout = next((s for s in _steps(job) if s.get("name") == "Checkout the upstream core"), None)
        if checkout is None:
            if name in ("rust", "checks", "upstream", "bench"):
                problems.append(f"gate.yml: the {name} job does not check the upstream core out")
            continue
        if checkout["with"].get("path") != "protocore" or upstream_file.get("path") != "../protocore":
            problems.append(f"gate.yml: the {name} job does not check the upstream core out at protocore, "
                            "beside the repository, as export/UPSTREAM's path expects")
        elif checkout["with"].get("fetch-depth") != 0:
            problems.append(f"gate.yml: the {name} job's upstream checkout is shallow: the pin is a commit, not a tip")
    versions = set(re.findall(r'maturin==([0-9.]+)"', texts[SETUP]))
    wheels_maturin = (wheels.get("env") or {}).get("MATURIN_VERSION")
    if len(versions) != 1 or wheels_maturin not in versions:
        problems.append(f"maturin is not installed at one fixed version (setup: {sorted(versions)}, "
                        f"wheels.yml: {wheels_maturin})")

    # --- the wheels ---------------------------------------------------------------------
    build = (wheels.get("jobs") or {}).get("build") or {}
    smoke = (wheels.get("jobs") or {}).get("smoke") or {}
    if (build.get("strategy") or {}).get("matrix", {}).get("arch") != ["x86_64", "aarch64"]:
        problems.append("wheels.yml: the build job does not build x86_64 and aarch64")
    makers = [s for s in _steps(build) if str(s.get("uses", "")).startswith("PyO3/maturin-action")]
    for step in makers:
        given = step.get("with") or {}
        if given.get("command", "build") == "build" and (
                given.get("manylinux") != "2_28" or "--compatibility manylinux_2_28" not in given.get("args", "")
                or "--locked" not in given.get("args", "")):
            problems.append(f"wheels.yml: step {step.get('name')!r} does not build a locked manylinux_2_28 wheel")
    if not any((s.get("with") or {}).get("command") == "sdist" for s in makers):
        problems.append("wheels.yml: no sdist is built")
    if "auditwheel" not in _commands(build):
        problems.append("wheels.yml: the wheels are not checked with auditwheel")
    if (smoke.get("strategy") or {}).get("matrix", {}).get("python") != ["cp312", "cp313", "cp314"] \
            or "export/scripts/gate_wheel_smoke.py" not in _commands(smoke) or smoke.get("needs") != "build":
        problems.append("wheels.yml: the smoke job does not run gate_wheel_smoke.py on cp312, cp313 and cp314")
    if "pyo3/extension-module" not in read("pyproject.toml") or 'abi3-py312' not in \
            read("crates/protocore-py/Cargo.toml"):
        problems.append("the wheel is not an abi3 (cp312) extension module")

    # --- the release ------------------------------------------------------------------
    rjobs = release.get("jobs") or {}
    if (rjobs.get("wheels") or {}).get("uses") != "./.github/workflows/wheels.yml":
        problems.append("release.yml: the release does not build with wheels.yml")
    if 'v$version' not in _commands(rjobs.get("version") or {}):
        problems.append("release.yml: the tag is not checked against pyproject.toml's version")
    return problems


def main() -> int:
    try:
        import yaml  # noqa: F401
    except ImportError:
        if os.environ.get("CI"):
            print("FAIL  workflow: PyYAML is not installed on the CI; the workflows are not checked")
            return 1
        print("workflow: PyYAML is not installed here; the workflows are not checked")
        return 0
    texts = {}
    for path in FILES:
        try:
            texts[path] = (REPO_ROOT / path).read_text(encoding="utf-8")
        except OSError:
            pass
    problems = check(texts)
    for line in problems:
        print(f"FAIL  {line}")
    if problems:
        return 1
    print(f"workflow: {', '.join(p.name for p in FILES)} parse; the jobs run every group of scripts/gate.sh, "
          "pinned actions, nothing soft, wheels manylinux_2_28 x86_64+aarch64 with smoke, the release publishes "
          "nothing")
    return 0


if __name__ == "__main__":
    sys.exit(main())
