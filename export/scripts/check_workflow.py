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
* the gate's jobs: ``lint`` on a hosted runner (``scripts/gate_ci.sh lint``
  and ``cargo deny`` on ``deny.toml``), ``wheels`` (wheels.yml with the gate's
  wheel), ``gate`` (every group of ``scripts/gate.sh``'s ``ALL_STEPS`` on
  ``reference_env.toml``'s ``python``) and ``matrix`` (``gate_ci.sh --matrix``
  on each ``matrix`` version) on the self-hosted runner, none for a pull
  request from a fork; ``gate_ci.sh`` maps the exit status 0 / 3 / anything
  else as the gate defines it;
* ``gate`` and ``matrix`` take the wheels job's wheels (``needs: wheels``,
  ``GATE_WHEELS_FROM``); the gate job installs every interpreter the golden
  checks answer on and fetches the crates ``third_party`` reads offline; a
  self-hosted job keeps ``target/`` (``clean: false``) and removes untracked
  files itself (``git clean -ffd``);
* the upstream core is checked out at ``protocore`` with its history, where
  ``export/UPSTREAM``'s path expects it; the files, keys and scripts the steps
  name exist (and the scripts are executable); maturin is one fixed version in
  the action, wheels.yml and ``scripts/gate_manylinux.sh``;
* wheels.yml builds, on the self-hosted runner, manylinux_2_28 wheels for
  x86_64 and aarch64 and the gate's wheel with ``scripts/gate_manylinux.sh``,
  the sdist, gives the containers limits of their own, and smoke-tests every
  release wheel on cp312, cp313 and cp314 with ``scripts/gate_wheel_smoke.sh``;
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
GATE_JOBS = ("lint", "wheels", "gate", "matrix")
#: The jobs of gate.yml on the self-hosted runner, and its labels.
SELF_HOSTED_JOBS = ("gate", "matrix")
SELF_HOSTED = ["self-hosted", "linux", "x64", "protocore-rust"]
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
    guard = "github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository"
    for name, job in jobs.items():
        if job.get("if") != guard:
            problems.append(f"gate.yml: the {name} job may run for a pull request from a fork (if: {guard})")
    for name in SELF_HOSTED_JOBS:
        if jobs[name].get("runs-on") != SELF_HOSTED:
            problems.append(f"gate.yml: the {name} job does not run on the self-hosted runner {SELF_HOSTED}")
    if str(jobs["lint"].get("runs-on", "")).startswith("ubuntu-") is False:
        problems.append("gate.yml: the lint job is not on a hosted runner (it must be seen when the self-hosted one "
                        "is down)")
    gate_sh, ci_sh = read("scripts/gate.sh"), read("scripts/gate_ci.sh")
    all_steps_line = re.search(r'^ALL_STEPS="([a-z,]+)"$', gate_sh, re.M)
    groups = all_steps_line.group(1).split(",") if all_steps_line else []
    if not groups:
        problems.append("scripts/gate.sh has no ALL_STEPS line")
    whole = re.search(r"scripts/gate_ci\.sh +([a-z,]+)", _commands(jobs["gate"]))
    if not whole or whole.group(1).split(",") != groups:
        problems.append(f"gate.yml: the gate job does not run every group of scripts/gate.sh "
                        f"(scripts/gate_ci.sh {','.join(groups)})")
    if not re.search(r"^\s*scripts/gate_ci\.sh lint\s*$", _commands(jobs["lint"]), re.M):
        problems.append("gate.yml: the lint job does not run the gate's lint steps (scripts/gate_ci.sh lint)")
    if 'scripts/gate_ci.sh --matrix "$PYTHON"' not in _commands(jobs["matrix"]):
        problems.append("gate.yml: the matrix job does not run scripts/gate_ci.sh --matrix")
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
    if "sed -n '/^== bench ==$/,$p' target/gate/bench.log" not in _commands(jobs["gate"]) or "run bench " not in gate_sh \
            or '"$LOG_DIR/bench.json"' not in gate_sh or 'print("\\n== bench ==")' not in read("bench/bench_gate.py"):
        problems.append("gate.yml: the bench summary reads a log or block the gate does not write")

    env = tomllib.loads(read("export/gate/reference_env.toml"))
    if (jobs["matrix"].get("strategy") or {}).get("matrix", {}).get("python") != env["matrix"]:
        problems.append(f"gate.yml: the matrix job's versions {(jobs['matrix'].get('strategy') or {}).get('matrix')} "
                        f"are not reference_env.toml's matrix {env['matrix']}")
    if env["python"] not in str(jobs["gate"].get("name", "")):
        problems.append(f"gate.yml: the gate job does not name reference_env.toml's python {env['python']}")
    for name in ("gate", "matrix"):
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
    if (jobs["wheels"].get("with") or {}).get("gate-wheel") is not True \
            or jobs["wheels"].get("uses") != "./.github/workflows/wheels.yml":
        problems.append("gate.yml: the wheels job is not wheels.yml with the gate's wheel")
    setup_with = {name: next((s.get("with") or {} for s in _steps(job)
                              if s.get("uses") == "./protocore-rust/.github/actions/setup"), None)
                  for name, job in jobs.items() if name != "wheels"}
    for name, given in setup_with.items():
        if given is None:
            problems.append(f"gate.yml: the {name} job does not install the gate's tools (.github/actions/setup)")
    gate_pythons = str((setup_with.get("gate") or {}).get("pythons", "")).split()
    if sorted(gate_pythons) != sorted([env["python"], *env["matrix"]]):
        problems.append(f"gate.yml: the gate job installs {gate_pythons}, the golden checks answer on "
                        f"{[env['python'], *env['matrix']]}")
    if not re.search(r"^\s*cargo fetch --locked\s*$", _commands(jobs["gate"]), re.M):
        problems.append("gate.yml: the gate job does not fetch the crates (third_party reads them offline)")
    if not re.search(r"^\s*cargo deny --locked check\s*$", _commands(jobs["lint"]), re.M) \
            or not (root / "deny.toml").is_file():
        problems.append("gate.yml: the lint job does not run cargo deny on deny.toml")
    for path, doc in ((WORKFLOW, gate), (WHEELS, wheels)):
        for name, job in (doc.get("jobs") or {}).items():
            if job.get("runs-on") != SELF_HOSTED:
                continue
            checkout = next((s for s in _steps(job) if s.get("name") == "Checkout"), None)
            cleaned = any(re.search(r"^git clean -ffd\b", s.get("run", "")) for s in _steps(job))
            if checkout is None or (checkout.get("with") or {}).get("clean") is not False or not cleaned:
                problems.append(f"{path.name}: the self-hosted job {name} does not keep target/ and remove "
                                "untracked files (checkout clean: false, then git clean -ffd)")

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
            if name in SELF_HOSTED_JOBS:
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
    for name, job in (("build", build), ("smoke", smoke)):
        if job.get("runs-on") != SELF_HOSTED:
            problems.append(f"wheels.yml: the {name} job does not run on the self-hosted runner {SELF_HOSTED}")
    built = _commands(build)
    for arch, extra in (("x86_64", ""), ("x86_64", " --features gate"), ("aarch64", "")):
        if f"scripts/gate_manylinux.sh --arch {arch}{extra}\n" not in built + "\n":
            problems.append(f"wheels.yml: the build job does not run scripts/gate_manylinux.sh --arch {arch}{extra}")
    manylinux = read("scripts/gate_manylinux.sh")
    if "--compatibility manylinux_2_28" not in manylinux or "--locked" not in manylinux \
            or "auditwheel" not in manylinux:
        problems.append("scripts/gate_manylinux.sh does not build a locked manylinux_2_28 wheel and check it")
    if "maturin sdist" not in built or "rust-toolchain.toml" not in built:
        problems.append("wheels.yml: no sdist is built and checked")
    if not re.search(r"--memory=\d", str((wheels.get("env") or {}).get("GATE_DOCKER_ARGS", ""))) \
            or "GATE_DOCKER_ARGS" not in manylinux or "GATE_DOCKER_ARGS" not in read("scripts/gate_wheel_smoke.sh"):
        problems.append("wheels.yml: the containers run without limits of their own (GATE_DOCKER_ARGS --memory)")
    smoke_matrix = (smoke.get("strategy") or {}).get("matrix", {})
    if smoke_matrix.get("python") != ["cp312", "cp313", "cp314"] or smoke_matrix.get("arch") != ["x86_64", "aarch64"] \
            or "scripts/gate_wheel_smoke.sh" not in _commands(smoke) or smoke.get("needs") != "build" \
            or "export/scripts/gate_wheel_smoke.py" not in read("scripts/gate_wheel_smoke.sh"):
        problems.append("wheels.yml: the smoke job does not run gate_wheel_smoke.sh on x86_64 and aarch64, "
                        "cp312, cp313 and cp314")
    if "maturin==" + str((wheels.get("env") or {}).get("MATURIN_VERSION")) not in texts[SETUP] \
            or f'maturin_version={(wheels.get("env") or {}).get("MATURIN_VERSION")}' not in manylinux:
        problems.append("maturin is not one fixed version in the setup action, wheels.yml and gate_manylinux.sh")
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
