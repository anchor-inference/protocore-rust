#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The CI workflows checked on this machine, since they only run on GitHub.

    check_workflow.py            # exit 0: no problems; 1: the problems are listed

``.github/workflows/gate.yml`` (the gate, cut into jobs), ``wheels.yml`` (the
manylinux wheels and their smoke, called by both), ``platforms.yml`` (the
Windows and macOS wheels on hosted runners, called by the release and started
by hand), ``release.yml`` (a tag) and the composite action
``.github/actions/setup``. Static checks:

* every file parses; the gate runs on pull requests and pushes to main, the
  release on tags ``v*``; every workflow's permissions are ``contents: read``;
* nothing may fail softly: no ``continue-on-error`` on a job or a step, every
  matrix is ``fail-fast: false``, every job has a ``timeout-minutes``;
* every action outside the repository is pinned to a commit (40 hex digits);
* the gate's jobs: on hosted runners ``lint`` (``scripts/gate_ci.sh lint``
  and ``cargo deny`` on ``deny.toml``), ``stack-depth``
  (``ports_stack_depth``), ``miri`` (a subset of the runtime crate) and
  ``fuzz`` (every target, 60 s); on the self-hosted runner ``wheels``
  (wheels.yml with the gate's wheel), ``gate`` (every group of
  ``scripts/gate.sh``'s ``ALL_STEPS`` on ``reference_env.toml``'s ``python``),
  ``matrix`` (``gate_ci.sh --matrix`` on each ``matrix`` version) and
  ``debug`` (``gate_ci.sh --debug``: a part of the pin's suite on debug
  wheels); none for a pull request from a fork, and for a pull request of the
  repository the self-hosted ones only after ``approve`` - the environment
  ``self-hosted-pr``, failing closed without required reviewers - which waits
  for ``pr-review``; ``gate_ci.sh`` maps the exit status 0 / 3 / anything
  else as the gate defines it, and the upstream verdict is
  ``upstream_verdict`` (RED only for ``ACCEPTED_RED``);
* a self-hosted job runs the repository's code only through
  ``scripts/gate_container.sh`` (directly or in ``gate_manylinux.sh`` /
  ``gate_wheel_smoke.sh``): no ``container:`` or ``services:`` (the runner
  would mount the docker socket into them), no tools installed on the machine,
  no ``cargo``/``python``/``uv``/gate script started outside the container, a
  fresh checkout; the container runs as the user, without capabilities, with a
  HOME of its own and the cache of the trust class ``GATE_CI_CLASS`` (``pr``
  or ``trusted``), with memory limits of its own;
* ``gate`` and ``matrix`` take the wheels job's wheels (``needs: wheels``,
  ``GATE_WHEELS_FROM=/w/in/wheels``, the artifact read-only), which
  ``run_upstream_tests.py`` verifies against their manifest; the gate job
  installs every interpreter the golden checks answer on and fetches the
  crates ``third_party`` reads offline;
* pins (``scripts/gate_pins.sh``): images by digest, uv, rustup-init, PyYAML
  and qemu by sha256, uv at ``reference_env.toml``'s version, a dated
  nightly, maturin at one version; no ``sh.rustup.rs``, uv install script or
  image by tag anywhere the CI reads;
* the upstream core is checked out at ``protocore`` with its history, where
  ``export/UPSTREAM``'s path expects it; the files, keys and scripts the steps
  name exist (and the scripts are executable);
* wheels.yml builds, on the self-hosted runner, manylinux_2_28 wheels for
  x86_64 and aarch64 and the gate's wheel with ``scripts/gate_manylinux.sh``,
  the sdist, writes their manifest (``gate_manifest.py write``), gives the
  containers limits of their own, and smoke-tests every release wheel on
  cp312, cp313, cp314 and cp315 with ``scripts/gate_wheel_smoke.sh``, which verifies
  the manifest first;
* platforms.yml builds, on a hosted runner of each platform, the release
  wheel and the gate's wheel of win_amd64, macosx_11_0_arm64 and
  macosx_10_12_x86_64 (``scripts/gate_platform.sh build``, which checks the
  wheel's name, adds and verifies ``Provides-Dist``), writes their manifest,
  smoke-tests every release wheel on reference_env.toml's interpreters
  (``scripts/gate_platform.sh smoke``) and runs the binding's tests on the gate
  wheel against the pinned upstream core (``scripts/gate_platform.sh
  binding``); the uv it fetches is pinned by sha256 per platform;
* the release verifies each build's manifest (manylinux and platforms), runs
  the host recipes of ``docs/migration.md`` on the x86_64 release wheel
  (``scripts/gate_migration_recipe.sh``), collects and keeps the artifact, and
  only then publishes it as the GitHub Release of the tag: one job, ``publish``,
  the only one with ``contents: write``, after ``collect``, verifies the
  artifact again, writes SHA256SUMS over the flat files and runs ``gh release
  create --verify-tag``. Nothing else publishes: no package index upload, no
  ``maturin publish``, no release written by any other job or workflow.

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
PLATFORMS = WORKFLOWS / "platforms.yml"
SETUP = Path(".github") / "actions" / "setup" / "action.yml"
FILES = (WORKFLOW, WHEELS, RELEASE, PLATFORMS, SETUP)

#: The jobs of gate.yml and what each must run.
GATE_JOBS = ("lint", "miri", "fuzz", "pr-review", "approve", "wheels", "gate", "matrix", "debug", "stack-depth")
#: The jobs of gate.yml on a hosted runner (fresh per job) that run the repository's code.
HOSTED_JOBS = ("lint", "miri", "fuzz")
#: The jobs of gate.yml on the self-hosted runner that run the pin's suite, and the runner's labels.
SELF_HOSTED_JOBS = ("gate", "matrix", "debug")
#: Every job of gate.yml on the self-hosted runner (``wheels`` calls wheels.yml there).
ON_THE_RUNNER = ("wheels", "gate", "matrix", "debug", "stack-depth")
SELF_HOSTED = ["self-hosted", "linux", "x64", "protocore-rust"]
#: The hardening jobs and a command each must run.
HARDENING = {"stack-depth": "-- cargo test --locked -p protocore --test ports_stack_depth",
             "miri": 'miri test --locked -p protocore --lib',
             "fuzz": "-max_total_time=60"}
#: The environment whose reviewers let a pull request onto the self-hosted runner.
ENVIRONMENT = "self-hosted-pr"
FORK_GUARD = ("github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == "
              "github.repository")
PR_ONLY = ("github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == "
           "github.repository")
APPROVED = ("!cancelled() && (github.event_name != 'pull_request' && needs.approve.result == 'skipped' "
            "|| github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == "
            "github.repository && needs.approve.result == 'success')")
AFTER_WHEELS = "!cancelled() && needs.wheels.result == 'success'"
#: The trust class of a run: its own cache on the self-hosted runner.
CLASS = "${{ github.event_name == 'pull_request' && 'pr' || 'trusted' }}"
#: A command of the repository's code (or a tool that builds or runs it) in a self-hosted step, outside
#: scripts/gate_container.sh.
_ON_THE_MACHINE = re.compile(r"(^|[\s;&|(`])(cargo|rustup|rustc|python3?|uv|uvx|maturin|pip3?|pytest|"
                             r"scripts/gate(?:_ci|_matrix|_debug|_tools)?\.sh|export/scripts/\S+)(?=[\s;&|)]|$)", re.M)
#: A download or an image the pins do not hold.
_UNPINNED = re.compile(r"https://sh\.rustup\.rs|astral\.sh/uv/[^\s\"']*install\.sh|"
                       r"(?:quay\.io|ghcr\.io|docker\.io)/[a-z0-9./_-]+:(?:latest|aarch64|x86_64)\b")


#: A requirement of a hashed lock: ``name==version \`` and then its ``--hash=sha256:`` lines.
_LOCK_ENTRY = re.compile(r"^([A-Za-z0-9_.-]+)==([^\s\\;]+)[^\n]*\\\n((?:\s+--hash=sha256:[0-9a-f]{64}(?: \\)?\n)+)", re.M)


def _build_tools(pins: dict[str, str], tools_sh: str, lock: str, workflows: str) -> list[str]:
    """maturin and auditwheel: one version each (scripts/gate_pins.sh), installed by scripts/gate_tools.sh from
    export/gate/build_tools.lock, where every package is held by the sha256 of every file the index lists."""
    problems = []
    entries = {name.lower(): (version, hashes) for name, version, hashes in _LOCK_ENTRY.findall(lock)}
    for tool, key in (("maturin", "GATE_MATURIN_VERSION"), ("auditwheel", "GATE_AUDITWHEEL_VERSION")):
        version = pins.get(key, "")
        if not re.fullmatch(r"\d+\.\d+\.\d+", version):
            problems.append(f"{tool} is not one fixed version ({key} of scripts/gate_pins.sh)")
        elif tool not in entries or entries[tool][0] != version:
            problems.append(f"{tool}: {key}={version} is not the version of export/gate/build_tools.lock "
                            f"({entries.get(tool, ('absent',))[0]})")
    for name, (version, hashes) in entries.items():
        if not hashes.strip():
            problems.append(f"export/gate/build_tools.lock: {name}=={version} has no sha256")
    requirements = [line for line in lock.splitlines()
                    if re.match(r"^[A-Za-z0-9_.-]+(==|>=|<=|~=|<|>|\s|$)", line) and not line.startswith("#")]
    if len(requirements) != len(entries):
        problems.append("export/gate/build_tools.lock: a requirement without a pinned version and sha256 "
                        f"({len(requirements)} lines, {len(entries)} hashed entries)")
    sync = [line for line in tools_sh.splitlines() if "uv pip sync" in line]
    if len(sync) != 1 or "--require-hashes" not in sync[0] or "--no-build" not in sync[0] \
            or "export/gate/build_tools.lock" not in sync[0] or "uv tool install" in tools_sh:
        problems.append("maturin and auditwheel are not installed by hash (scripts/gate_tools.sh: `uv pip sync "
                        "--require-hashes` over export/gate/build_tools.lock)")
    if re.search(r"(?:maturin|auditwheel)==[0-9]|uv tool install|pip3? install[^\n]*(?:maturin|auditwheel)", workflows):
        problems.append("maturin or auditwheel is installed by a workflow, not by scripts/gate_tools.sh (build_tools.lock)")
    return problems


def _pins(text: str) -> dict[str, str]:
    """``KEY=value`` lines of scripts/gate_pins.sh."""
    return dict(line.split("=", 1) for line in text.splitlines() if re.match(r"^[A-Z0-9_]+=", line))
_PINNED = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}$")
_PUBLISH = re.compile(r"pypa/gh-action-pypi-publish|twine|maturin publish|maturin upload|command:\s*(publish|upload)"
                      r"|PYPI_", re.I)
#: A write to a GitHub Release: only the release's publish job does it.
_RELEASE_WRITE = re.compile(r"action-gh-release|gh release (create|upload|edit|delete)|/releases\b", re.I)
#: The platform tags of the hosted builds and the runner each is built and tested on.
PLATFORM_RUNNERS = {"win_amd64": "windows-2025", "macosx_11_0_arm64": "macos-15",
                    "macosx_10_12_x86_64": "macos-15-intel"}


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

    gate, wheels, release, platforms, setup = (docs[p] for p in FILES)

    # --- triggers and permissions ---------------------------------------------
    triggers = _on(gate)
    if set(triggers) != {"pull_request", "push"} or (triggers.get("push") or {}).get("branches") != ["main"]:
        problems.append("gate.yml: the triggers are not pull_request and push to main")
    if set(_on(wheels)) != {"workflow_call"}:
        problems.append("wheels.yml: it is not a reusable workflow (on: workflow_call only)")
    if set(_on(release)) != {"push"} or (_on(release).get("push") or {}).get("tags") != ["v*"] \
            or "branches" in (_on(release).get("push") or {}):
        problems.append("release.yml: the trigger is not a push of a tag v*")
    if set(_on(platforms)) != {"workflow_call", "workflow_dispatch"}:
        problems.append("platforms.yml: it is not called by the release and started by hand only "
                        "(on: workflow_call and workflow_dispatch)")
    for path, doc in ((WORKFLOW, gate), (WHEELS, wheels), (RELEASE, release), (PLATFORMS, platforms)):
        if doc.get("permissions") != {"contents": "read"}:
            problems.append(f"{path.name}: permissions are not contents: read")

    # --- nothing fails softly; actions are pinned ---------------------------------
    all_steps: list[tuple[str, dict]] = []
    for path, doc in ((WORKFLOW, gate), (WHEELS, wheels), (RELEASE, release), (PLATFORMS, platforms)):
        for name, job in (doc.get("jobs") or {}).items():
            where = f"{path.name}: job {name}"
            if "continue-on-error" in job:
                problems.append(f"{where} may fail without failing the workflow")
            allowed = {(WORKFLOW, "approve"): {"contents": "read", "actions": "read"},
                       (RELEASE, "publish"): {"contents": "write"}}.get((path, name))
            if "permissions" in job and job["permissions"] != allowed:
                problems.append(f"{where} has permissions of its own {job['permissions']} (only gate.yml's approve "
                                "job reads actions, to see the environment's rules, and only release.yml's publish "
                                "job writes, the Release of the tag)")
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
            problems.append(f"{path.name}: publishes ({_PUBLISH.search(texts[path]).group(0)!r}); nothing goes to a "
                            "package index")
    for path, doc in ((WORKFLOW, gate), (WHEELS, wheels), (RELEASE, release), (PLATFORMS, platforms)):
        for name, job in (doc.get("jobs") or {}).items():
            if (path, name) == (RELEASE, "publish"):
                continue
            for step in _steps(job):
                found = _RELEASE_WRITE.search(step.get("run", "") + str(step.get("uses", "")))
                if found:
                    problems.append(f"{path.name}: job {name} writes a GitHub Release ({found.group(0)!r}); only "
                                    "release.yml's publish job does")
    found = _RELEASE_WRITE.search(texts[SETUP])
    if found:
        problems.append(f"{SETUP}: writes a GitHub Release ({found.group(0)!r}); only release.yml's publish job does")
    if (setup.get("runs") or {}).get("using") != "composite":
        problems.append(f"{SETUP}: not a composite action")

    # --- the gate's jobs ----------------------------------------------------------
    jobs = gate.get("jobs") or {}
    missing = [j for j in GATE_JOBS if j not in jobs]
    if missing:
        problems.append(f"gate.yml: no job {', '.join(missing)}")
        return problems
    for name, job in jobs.items():
        want = {**{j: FORK_GUARD for j in HOSTED_JOBS}, **{j: PR_ONLY for j in ("pr-review", "approve")},
                **{j: APPROVED for j in ("wheels", "debug", "stack-depth")}, **{j: AFTER_WHEELS for j in ("gate", "matrix")}}
        if job.get("if") != want.get(name, FORK_GUARD):
            problems.append(f"gate.yml: the {name} job's if: is not {want.get(name, FORK_GUARD)!r} (a pull request "
                            "from a fork, or one nobody approved, would run it)")
    for name in SELF_HOSTED_JOBS + ("stack-depth",):
        if jobs[name].get("runs-on") != SELF_HOSTED:
            problems.append(f"gate.yml: the {name} job does not run on the self-hosted runner {SELF_HOSTED}")
    for name in HOSTED_JOBS + ("pr-review", "approve"):
        if not str(jobs[name].get("runs-on", "")).startswith("ubuntu-"):
            problems.append(f"gate.yml: the {name} job is not on a hosted runner")
    approve = jobs["approve"]
    if approve.get("environment") != ENVIRONMENT or approve.get("needs") != "pr-review" \
            or "required_reviewers" not in _commands(approve):
        problems.append(f"gate.yml: the approve job does not wait for a reviewer of the environment {ENVIRONMENT} "
                        "after pr-review, failing closed when the environment has no required reviewers")
    for name in ON_THE_RUNNER:
        needs = jobs[name].get("needs")
        if "approve" not in (needs if isinstance(needs, list) else [needs]):
            problems.append(f"gate.yml: the {name} job does not wait for the approve job")
    if (gate.get("env") or {}).get("GATE_CI_CLASS") != CLASS or (wheels.get("env") or {}).get("GATE_CI_CLASS") != CLASS:
        problems.append(f"gate.yml and wheels.yml do not set GATE_CI_CLASS: {CLASS} (a pull request's cache would "
                        "be a trusted build's)")
    gate_sh, ci_sh = read("scripts/gate.sh"), read("scripts/gate_ci.sh")
    all_steps_line = re.search(r'^ALL_STEPS="([a-z,]+)"$', gate_sh, re.M)
    groups = all_steps_line.group(1).split(",") if all_steps_line else []
    if not groups:
        problems.append("scripts/gate.sh has no ALL_STEPS line")
    # Every group of scripts/gate.sh runs on every push, each in one job and none twice: `lint` in the hosted lint
    # job (the same script on the same toolchain; the gate job does not run it again, which on the one self-hosted
    # runner is minutes of a queue of jobs), the others in the gate job.
    whole = re.search(r"scripts/gate_ci\.sh +([a-z,]+)", _commands(jobs["gate"]))
    in_gate = whole.group(1).split(",") if whole else []
    if not re.search(r"^\s*scripts/gate_ci\.sh lint\s*$", _commands(jobs["lint"]), re.M):
        problems.append("gate.yml: the lint job does not run the gate's lint steps (scripts/gate_ci.sh lint)")
    if sorted(in_gate + ["lint"]) != sorted(groups) or "lint" in in_gate:
        problems.append(f"gate.yml: the gate job does not run every group of scripts/gate.sh the lint job does not "
                        f"(scripts/gate_ci.sh {','.join(g for g in groups if g != 'lint')}; "
                        f"the groups are {','.join(groups)}: a group runs in one job and in none twice)")
    if 'scripts/gate_ci.sh --matrix "$PYTHON"' not in _commands(jobs["matrix"]):
        problems.append("gate.yml: the matrix job does not run scripts/gate_ci.sh --matrix")
    if "scripts/gate_ci.sh --debug" not in _commands(jobs["debug"]) or "--debug" not in ci_sh \
            or "GATE_WHEEL_PROFILE=debug" not in read("scripts/gate_debug.sh") \
            or 'PROFILE_ENV = "GATE_WHEEL_PROFILE"' not in read("export/scripts/run_upstream_tests.py"):
        problems.append("gate.yml: the debug job does not run the pin's suite on debug wheels "
                        "(scripts/gate_ci.sh --debug, GATE_WHEEL_PROFILE=debug)")
    for name, needed in HARDENING.items():
        if needed not in _commands(jobs[name]):
            problems.append(f"gate.yml: the {name} job does not run {needed!r}")
    for code, line in (("0", r'echo "gate PASS"'), ("3", r'echo "::warning::gate RED'),
                       ("*", r'echo "::error::gate FAIL')):
        if not re.search(rf"^\s+{re.escape(code)}\) {line}", ci_sh, re.M):
            problems.append(f"scripts/gate_ci.sh: the exit status {code} is not mapped as the gate defines it")
    if not re.search(r"^\s+3\) echo [^\n]*;;$", ci_sh, re.M) or not re.search(r"^exit 0$", ci_sh, re.M):
        problems.append("scripts/gate_ci.sh: a RED run does not end the job green")
    runner = read("export/scripts/run_upstream_tests.py")
    if "ACCEPTED_RED = {" not in runner or "def upstream_verdict(" not in runner \
            or "status, failing, accepted = upstream_verdict(" not in runner:
        problems.append("run_upstream_tests.py: the whole run's verdict is not upstream_verdict (RED only for "
                        "ACCEPTED_RED, every other state short of a pass a FAIL)")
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
    if """sed -n '/^== bench ==$/,$p' "$GATE_CI_TARGET/gate/bench.log\"""" not in _commands(jobs["gate"]) \
            or "run bench " not in gate_sh or '"$LOG_DIR/bench.json"' not in gate_sh \
            or 'print("\\n== bench ==")' not in read("bench/bench_gate.py") \
            or "GATE_CI_TARGET=" not in read("scripts/gate_container.sh"):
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
        if (job.get("env") or {}).get("GATE_WHEELS_FROM") != "/w/in/wheels" \
                or '--in wheels="$RUNNER_TEMP/ci-wheels"' not in _commands(job) or "GATE_WHEELS_FROM" not in runner:
            problems.append(f"gate.yml: the {name} job does not run on the wheels job's wheels (GATE_WHEELS_FROM "
                            "/w/in/wheels, the artifact given to the container read-only)")
        if not any(str(s.get("uses", "")).startswith("actions/download-artifact")
                   and (s.get("with") or {}).get("name") == "wheels-x86_64" for s in _steps(job)):
            problems.append(f"gate.yml: the {name} job does not download wheels-x86_64")
    if "gate_manifest.verify(folder, head)" not in runner:
        problems.append("run_upstream_tests.py does not verify GATE_WHEELS_FROM against its manifest")
    if (jobs["wheels"].get("with") or {}).get("gate-wheel") is not True \
            or jobs["wheels"].get("uses") != "./.github/workflows/wheels.yml":
        problems.append("gate.yml: the wheels job is not wheels.yml with the gate's wheel")
    # scripts/gate_tools.sh refuses an interpreter reference_env.toml does not
    # name, and it only says so on the runner: the tag's release run once died
    # on a bare "3.12" there, after the wheels were built.
    for path, doc in ((WORKFLOW, gate), (WHEELS, wheels), (RELEASE, release), (PLATFORMS, platforms)):
        for name, job in (doc.get("jobs") or {}).items():
            for step in _steps(job):
                if step.get("uses") != "./protocore-rust/.github/actions/setup":
                    continue
                for version in str((step.get("with") or {}).get("pythons", "")).split():
                    if "${{" not in version and version not in [env["python"], *env["matrix"]]:
                        problems.append(f"{path.name}: job {name} installs python {version}, which is not in "
                                        f"reference_env.toml ({[env['python'], *env['matrix']]})")
    for name in HOSTED_JOBS:
        if not any(s.get("uses") == "./protocore-rust/.github/actions/setup" for s in _steps(jobs[name])):
            problems.append(f"gate.yml: the {name} job does not install the gate's tools (.github/actions/setup)")
    pythons = re.search(r'--pythons "([0-9. ]+)"', _commands(jobs["gate"]))
    gate_pythons = pythons.group(1).split() if pythons else []
    if sorted(gate_pythons) != sorted([env["python"], *env["matrix"]]):
        problems.append(f"gate.yml: the gate job installs {gate_pythons}, the golden checks answer on "
                        f"{[env['python'], *env['matrix']]}")
    if "cargo fetch --locked" not in _commands(jobs["gate"]):
        problems.append("gate.yml: the gate job does not fetch the crates (third_party reads them offline)")
    if not re.search(r"^\s*cargo deny --locked check\s*$", _commands(jobs["lint"]), re.M) \
            or not (root / "deny.toml").is_file():
        problems.append("gate.yml: the lint job does not run cargo deny on deny.toml")

    # --- the self-hosted jobs run the repository's code in containers only ------------
    container_sh = read("scripts/gate_container.sh")
    for needed in ("--cap-drop=ALL", "--security-opt=no-new-privileges", '--user "$(id -u):$(id -g)"',
                   "$cache_root/$class", "-v \"$job/home:/home/ci\""):
        if needed not in container_sh:
            problems.append(f"scripts/gate_container.sh does not run its container with {needed}")
    if re.search(r"docker\.sock|-v \"?\$HOME|--privileged", container_sh + read("scripts/gate_manylinux.sh")
                 + read("scripts/gate_wheel_smoke.sh")):
        problems.append("a container of the CI sees the docker socket or the machine's HOME, or is privileged")
    for path, doc in ((WORKFLOW, gate), (WHEELS, wheels)):
        for name, job in (doc.get("jobs") or {}).items():
            if job.get("runs-on") != SELF_HOSTED:
                continue
            where = f"{path.name}: the self-hosted job {name}"
            if "container" in job or "services" in job:
                problems.append(f"{where} uses container:/services: (the runner mounts the docker socket into it); "
                                "its commands go through scripts/gate_container.sh")
            for step in _steps(job):
                if step.get("uses") == "./protocore-rust/.github/actions/setup":
                    problems.append(f"{where} installs tools on the machine (.github/actions/setup)")
                if step.get("name") == "Checkout" and (step.get("with") or {}).get("clean") is False:
                    problems.append(f"{where} keeps the files of an earlier job in its checkout (clean: false)")
                command = step.get("run", "")
                host = command.split("scripts/gate_container.sh", 1)[0]
                found = _ON_THE_MACHINE.search(host)
                if found:
                    problems.append(f"{where}: step {step.get('name', '?')!r} runs {found.group(2)!r} on the machine, "
                                    "not in a container (scripts/gate_container.sh)")

    # --- pins -------------------------------------------------------------------------
    pins = _pins(read("scripts/gate_pins.sh"))
    for key in ("GATE_IMAGE_GATE", "GATE_IMAGE_X86_64", "GATE_IMAGE_AARCH64", "GATE_IMAGE_AARCH64_CROSS"):
        if not re.fullmatch(r"[a-z0-9./_-]+@sha256:[0-9a-f]{64}", pins.get(key, "")):
            problems.append(f"scripts/gate_pins.sh: {key} is not an image by digest")
    for key in ("GATE_UV_SHA256_X86_64", "GATE_RUSTUP_SHA256_X86_64", "GATE_PYYAML_SHA256", "GATE_PYYAML_SHA256_CP312",
                "GATE_PYYAML_SHA256_CP314",
                "GATE_QEMU_SHA256"):
        if not re.fullmatch(r"[0-9a-f]{64}", pins.get(key, "")):
            problems.append(f"scripts/gate_pins.sh: {key} is not a sha256")
    if pins.get("GATE_UV_VERSION") != env.get("uv"):
        problems.append(f"scripts/gate_pins.sh: uv {pins.get('GATE_UV_VERSION')} is not reference_env.toml's "
                        f"{env.get('uv')}")
    if not re.fullmatch(r"nightly-\d{4}-\d{2}-\d{2}", pins.get("GATE_NIGHTLY", "")):
        problems.append("scripts/gate_pins.sh: GATE_NIGHTLY is not a dated nightly")
    scripts_text = "\n".join(read(f) for f in ("scripts/gate_tools.sh", "scripts/gate_container.sh",
                                               "scripts/gate_manylinux.sh", "scripts/gate_wheel_smoke.sh"))
    for path in FILES:
        scripts_text += "\n" + texts[path]
    for found in _UNPINNED.finditer(scripts_text):
        problems.append(f"an unpinned download or image: {found.group(0)!r} (scripts/gate_pins.sh pins them)")
    tools_sh = read("scripts/gate_tools.sh")
    for needed in ("GATE_UV_SHA256_X86_64", "GATE_RUSTUP_SHA256_X86_64", "--require-hashes", "sha256sum"):
        if needed not in tools_sh:
            problems.append(f"scripts/gate_tools.sh does not check what it installs ({needed})")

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
        elif script.endswith(".sh") and not os.access(path, os.X_OK) \
                and not re.search(rf"(^|\s)\.\s+(\.\./)?{re.escape(script)}\b", commands, re.M):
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
    # --- the wheels ---------------------------------------------------------------------
    build = (wheels.get("jobs") or {}).get("build") or {}
    smoke = (wheels.get("jobs") or {}).get("smoke") or {}
    for name, job in (("build", build), ("smoke", smoke)):
        if job.get("runs-on") != SELF_HOSTED:
            problems.append(f"wheels.yml: the {name} job does not run on the self-hosted runner {SELF_HOSTED}")
    built = _commands(build)
    for arch, extra in (("x86_64", ""), ("x86_64", " --features gate"), ("aarch64", "")):
        if not re.search(rf"^\s*(?:\[ -z \"\$WITH_GATE_WHEEL\" \] \|\| )?build \"[^\"]+\" \"[^\"]+\" --arch {arch}{extra}$", built, re.M):
            problems.append(f"wheels.yml: the build job does not run scripts/gate_manylinux.sh --arch {arch}{extra}")
    # The builds run side by side; each is waited for and a build that fails fails the step. A build and the
    # prefixing of its output are one background job under ``pipefail``: its status is the build's, and waiting
    # for it waits for the last line of the output.
    if not re.search(r"\(\n\s*set -o pipefail\n[^\n]*scripts/gate_manylinux\.sh \"\$@\"[^\n]*\\\n"
                     r"[^\n]*\| sed -u[^\n]*\n\s*\) &\n", built) \
            or not re.search(r'wait "\$\{pids\[\$i\]\}" \|\| \{[^\n]*status=1', built) \
            or not re.search(r'exit "\$status"', built):
        problems.append("wheels.yml: the builds are not run side by side with every one waited for "
                        "(a build that fails must fail the step)")
    for arch in ("x86_64", "aarch64"):
        if f'scripts/gate_container.sh --handoff put wheels-{arch} "$RUNNER_TEMP/dist/{arch}"' not in built:
            problems.append(f"wheels.yml: the build job does not keep wheels-{arch} on the machine for the jobs that "
                            "follow (scripts/gate_container.sh --handoff put)")
    if "--slot \"wheels-$arch-$slot_kind\"" not in read("scripts/gate_manylinux.sh"):
        problems.append("scripts/gate_manylinux.sh: the builds share a slot (a cargo target directory and a "
                        "container's files), so they cannot run side by side")
    manylinux = read("scripts/gate_manylinux.sh")
    if "--compatibility manylinux_2_28" not in manylinux or "--locked" not in manylinux \
            or "auditwheel" not in manylinux or "scripts/gate_container.sh" not in manylinux:
        problems.append("scripts/gate_manylinux.sh does not build a locked manylinux_2_28 wheel in the CI's "
                        "container and check it")
    if "scripts/gate_manylinux.sh --sdist" not in built or "maturin sdist" not in manylinux \
            or "rust-toolchain.toml" not in built:
        problems.append("wheels.yml: no sdist is built and checked")
    if "export/scripts/gate_manifest.py write /w/out/dist/x86_64 /w/out/dist/aarch64" not in built or "gate_manifest.py verify" not in \
            read("scripts/gate_wheel_smoke.sh") or 'gate_manifest.py verify "built/wheels-$arch"' not in texts[RELEASE]:
        problems.append("wheels.yml: the builds are not written into a manifest, or the smoke or the release does "
                        "not verify it before it uses a file")
    if not re.search(r"--memory=\d", str((wheels.get("env") or {}).get("GATE_DOCKER_ARGS", ""))) \
            or "GATE_DOCKER_ARGS" not in container_sh or "GATE_DOCKER_ARGS" not in read("scripts/gate_wheel_smoke.sh") \
            or any(not re.search(r"--memory=\d", str((jobs[n].get("env") or {}).get("GATE_DOCKER_ARGS", "")))
                   for n in ("gate", "matrix", "debug", "stack-depth")):
        problems.append("the containers of the self-hosted jobs run without limits of their own "
                        "(GATE_DOCKER_ARGS --memory)")
    smoke_matrix = (smoke.get("strategy") or {}).get("matrix", {})
    if smoke_matrix.get("python") != ["cp312", "cp313", "cp314", "cp315"] or smoke_matrix.get("arch") != ["x86_64", "aarch64"] \
            or "scripts/gate_wheel_smoke.sh" not in _commands(smoke) or smoke.get("needs") != "build" \
            or "export/scripts/gate_wheel_smoke.py" not in read("scripts/gate_wheel_smoke.sh"):
        problems.append("wheels.yml: the smoke job does not run gate_wheel_smoke.sh on x86_64 and aarch64, "
                        "cp312, cp313, cp314 and cp315")
    # A job that takes the wheels takes them from this machine when the wheels job left them there and downloads
    # the artifact otherwise; either way run_upstream_tests.py / gate_wheel_smoke.sh verify them against their manifest.
    for where, job, wanted in (("the gate job", jobs["gate"], "wheels-x86_64"), ("the matrix job", jobs["matrix"], "wheels-x86_64"),
                               ("the smoke job", smoke, '"wheels-$ARCH"')):
        steps = _steps(job)
        kept = next((i for i, s_ in enumerate(steps) if s_.get("id") == "kept"), None)
        download = next((i for i, s_ in enumerate(steps) if str(s_.get("uses", "")).startswith("actions/download-artifact")),
                        None)
        if kept is None or download is None or kept > download \
                or f'scripts/gate_container.sh --handoff get {wanted} ' not in steps[kept].get("run", "") \
                or steps[download].get("if") != "steps.kept.outputs.found != 'true'":
            problems.append(f"gate.yml/wheels.yml: {where} does not take the wheels from this machine first and "
                            "download the artifact only when they are not there")
    if "--slot \"matrix-${PYTHON//./}\"" not in _commands(jobs["matrix"]) \
            or '--slot "smoke-$py"' not in read("scripts/gate_wheel_smoke.sh"):
        problems.append("a matrix leg or a smoke leg shares its slot (the cargo target, the logs and the container's "
                        "files) with another: the jobs cannot run side by side on more than one runner")
    problems += _build_tools(pins, tools_sh, read("export/gate/build_tools.lock"),
                             "\n".join(texts[p] for p in FILES))
    if "pyo3/extension-module" not in read("pyproject.toml") or 'abi3-py312' not in \
            read("crates/protocore-py/Cargo.toml"):
        problems.append("the wheel is not an abi3 (cp312) extension module")

    # --- the hosted platforms ---------------------------------------------------------
    pjobs = platforms.get("jobs") or {}
    platform_sh = read("scripts/gate_platform.sh")
    for name in ("build", "smoke", "binding"):
        job = pjobs.get(name) or {}
        matrix = (job.get("strategy") or {}).get("matrix") or {}
        runners = {entry.get("platform"): entry.get("runner") for entry in matrix.get("include") or []}
        if runners != PLATFORM_RUNNERS or job.get("runs-on") != "${{ matrix.runner }}":
            problems.append(f"platforms.yml: the {name} job does not run on {PLATFORM_RUNNERS} (platform: runner)")
        if name != "build" and job.get("needs") != "build":
            problems.append(f"platforms.yml: the {name} job does not take the wheels of the build job")
        if name != "build" and not any(str(s_.get("uses", "")).startswith("actions/download-artifact")
                                       and (s_.get("with") or {}).get("name") == "platform-${{ matrix.platform }}"
                                       for s_ in _steps(job)):
            problems.append(f"platforms.yml: the {name} job does not download its platform's build")
        if not re.search(r'scripts/gate_platform\.sh tools "\$PLATFORM"', _commands(job)):
            problems.append(f"platforms.yml: the {name} job does not install its tools with scripts/gate_platform.sh")
    built = _commands(pjobs.get("build") or {})
    if not re.search(r'^scripts/gate_platform\.sh build "\$PLATFORM" "\$RUNNER_TEMP/dist"$', built, re.M) \
            or not re.search(r'^scripts/gate_platform\.sh build "\$PLATFORM" "\$RUNNER_TEMP/dist" gate$', built, re.M):
        problems.append("platforms.yml: the build job does not build the release wheel and the gate's wheel "
                        "(scripts/gate_platform.sh build)")
    if 'export/scripts/gate_manifest.py write "$RUNNER_TEMP/dist"' not in built \
            or platform_sh.count("export/scripts/gate_manifest.py verify") < 2:
        problems.append("platforms.yml: the builds are not written into a manifest, or the smoke or the binding "
                        "tests do not verify it before they install a file")
    upload = next((s_ for s_ in _steps(pjobs.get("build") or {})
                   if str(s_.get("uses", "")).startswith("actions/upload-artifact")), {})
    if (upload.get("with") or {}).get("name") != "platform-${{ matrix.platform }}":
        problems.append("platforms.yml: the build is not kept as the artifact platform-<platform>")
    smoke_python = (((pjobs.get("smoke") or {}).get("strategy") or {}).get("matrix") or {}).get("python")
    wanted_python = sorted([env.get("python"), *env.get("matrix", [])], key=lambda v: tuple(map(int, v.split("."))))
    if smoke_python != wanted_python \
            or 'scripts/gate_platform.sh smoke "$PLATFORM" "$RUNNER_TEMP/dist" "$PY"' not in _commands(pjobs.get("smoke") or {}):
        problems.append(f"platforms.yml: the smoke job does not run scripts/gate_platform.sh smoke on every "
                        f"interpreter of reference_env.toml ({wanted_python})")
    binding = pjobs.get("binding") or {}
    upstream = next((s_ for s_ in _steps(binding) if s_.get("name") == "Checkout the upstream core"), {})
    if (upstream.get("with") or {}).get("repository") != "anchor-inference/protocore" \
            or (upstream.get("with") or {}).get("path") != "protocore" \
            or 'scripts/gate_platform.sh binding "$PLATFORM" "$RUNNER_TEMP/dist" ../protocore' not in _commands(binding):
        problems.append("platforms.yml: the binding job does not run the binding's tests against the pinned "
                        "upstream core (scripts/gate_platform.sh binding)")
    for needed in ("gate_dist_stub.py finish", "gate_dist_stub.py verify", "--require-hashes", "--locked",
                   "export/scripts/gate_wheel_smoke.py", "export/scripts/gate_platform_smoke.py",
                   "cp312-abi3-$platform.whl"):
        if needed not in platform_sh:
            problems.append(f"scripts/gate_platform.sh does not build or check a wheel as the release needs ({needed})")
    for key in ("GATE_UV_SHA256_WIN_AMD64", "GATE_UV_SHA256_MACOS_ARM64", "GATE_UV_SHA256_MACOS_X86_64"):
        if not re.fullmatch(r"[0-9a-f]{64}", pins.get(key, "")) or f"${key}" not in platform_sh:
            problems.append(f"scripts/gate_pins.sh: {key} is not a sha256 scripts/gate_platform.sh checks uv against")

    # --- the release ------------------------------------------------------------------
    rjobs = release.get("jobs") or {}
    if (rjobs.get("platforms") or {}).get("uses") != "./.github/workflows/platforms.yml":
        problems.append("release.yml: the release does not build the Windows and macOS wheels with platforms.yml")
    if (rjobs.get("wheels") or {}).get("uses") != "./.github/workflows/wheels.yml":
        problems.append("release.yml: the release does not build with wheels.yml")
    if 'v$version' not in _commands(rjobs.get("version") or {}):
        problems.append("release.yml: the tag is not checked against pyproject.toml's version")
    recipe = rjobs.get("recipe") or {}
    if recipe.get("needs") != "wheels" or "scripts/gate_migration_recipe.sh" not in _commands(recipe) \
            or "gate_manifest.py verify built/wheels-x86_64" not in _commands(recipe) \
            or "docs/migration.md" not in read("scripts/gate_migration_recipe.sh"):
        problems.append("release.yml: the recipes of docs/migration.md are not run on the release wheel "
                        "(scripts/gate_migration_recipe.sh, after the manifest is verified)")
    script = read("scripts/gate_migration_recipe.sh")
    if not all(marker in script for marker in ("```toml", "```bash", "```python", "uv lock && uv sync")):
        problems.append("scripts/gate_migration_recipe.sh: the recipes are not taken from the toml, bash and "
                        "python blocks of docs/migration.md")
    collect_needs = (rjobs.get("collect") or {}).get("needs")
    collect_needs = [collect_needs] if isinstance(collect_needs, str) else list(collect_needs or [])
    if "recipe" not in collect_needs or "wheels" not in collect_needs:
        problems.append("release.yml: the release artifacts are collected before the recipes of "
                        "docs/migration.md passed (collect needs wheels and recipe)")
    collected = _commands(rjobs.get("collect") or {})
    if "platforms" not in collect_needs or 'gate_manifest.py verify "built/platform-$platform"' not in collected \
            or any(f"'*-cp312-abi3-{tag}.whl'" not in collected for tag in PLATFORM_RUNNERS):
        problems.append("release.yml: the collect job does not take, verify and count the wheel of every platform "
                        f"({', '.join(PLATFORM_RUNNERS)})")
    publish = rjobs.get("publish") or {}
    published = _commands(publish)
    if publish.get("needs") != "collect" or publish.get("permissions") != {"contents": "write"} \
            or "gate_manifest.py verify release" not in published or "sha256sum -c SHA256SUMS" not in published \
            or not re.search(r"gh release create \"\$TAG\" [^\n]*--verify-tag", published) \
            or "gh release upload" in published or "--clobber" in published:
        problems.append("release.yml: the publish job does not create the Release of the tag once (gh release create "
                        "--verify-tag, never upload --clobber), after collect, from the verified artifact, with "
                        "contents: write")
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
          "self-hosted code in containers only and after approval, pinned actions, images and tools, nothing soft, "
          "wheels manylinux_2_28 x86_64+aarch64 and win_amd64, macOS arm64+x86_64 with manifest and smoke, the "
          "release publishes the Release of its tag and nothing else")
    return 0


if __name__ == "__main__":
    sys.exit(main())
