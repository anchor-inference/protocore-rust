#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``.github/workflows/gate.yml`` checked on this machine, since it only runs on GitHub.

    check_workflow.py            # exit 0: no problems; 1: the problems are listed

Static checks: the YAML parses and has the shape the gate expects (the
triggers, a matrix, no ``continue-on-error``, each step a command or an
action); every script a step runs exists and is executable; the interpreter
matrix is the one ``export/gate/reference_env.toml`` names; the files a step
reads (that file's keys, ``rust-toolchain.toml``, ``export/UPSTREAM``, the
files the cache key hashes) exist; the environment variables a step sets are
read by the scripts; what the job cuts out of a log and uploads is what
``scripts/gate.sh`` and the runner write; the exit codes it maps are the
gate's. Without PyYAML the check says so and passes: it is not the gate's
fault, and the owner's machine has it.
"""
from __future__ import annotations

import os
import re
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = Path(".github") / "workflows" / "gate.yml"


def check(text: str, root: Path = REPO_ROOT) -> list[str]:
    """The problems of the workflow ``text`` against the repository at ``root``."""
    import yaml

    problems: list[str] = []
    try:
        workflow = yaml.safe_load(text)
        job = workflow["jobs"]["gate"]
        steps = job["steps"]
    except (yaml.YAMLError, KeyError, TypeError) as error:
        return [f"the workflow does not parse into jobs.gate.steps: {error}"]

    def read(relative: str) -> str:
        return (root / relative).read_text(encoding="utf-8")

    # PyYAML reads the key ``on`` as the boolean True.
    triggers = workflow.get("on", workflow.get(True)) or {}
    if set(triggers) != {"pull_request", "push"} or (triggers.get("push") or {}).get("branches") != ["main"]:
        problems.append("the triggers are not pull_request and push to main")
    if workflow.get("permissions") != {"contents": "read"}:
        problems.append("permissions are not contents: read")
    if job.get("strategy", {}).get("fail-fast") is not False:
        problems.append("strategy.fail-fast is not false: one interpreter would hide the others")
    for step in steps:
        name = step.get("name", step.get("uses", "?"))
        if ("run" in step) == ("uses" in step):
            problems.append(f"step {name!r} is not exactly one of a command and an action")
        if "continue-on-error" in step:
            problems.append(f"step {name!r} may fail without failing the job")

    env = tomllib.loads(read("export/gate/reference_env.toml"))
    if job["strategy"]["matrix"]["python"] != [env["python"], *env["matrix"]]:
        problems.append(f"the matrix {job['strategy']['matrix']['python']} is not reference_env.toml's "
                        f"python and matrix {[env['python'], *env['matrix']]}")
    commands = "\n".join(step.get("run", "") for step in steps)
    for key in re.findall(r'\)\["(\w+)"\]', commands):
        if key not in env:
            problems.append(f"a step reads reference_env.toml[{key!r}], which is not there")

    scripts = sorted(set(re.findall(r"\bscripts/[A-Za-z0-9_./-]+\.sh\b", commands)))
    for needed in ("scripts/gate.sh", "scripts/gate_matrix.sh"):
        if needed not in scripts:
            problems.append(f"no step runs {needed}")
    for script in scripts:
        path = root / script
        if not path.is_file():
            problems.append(f"{script} is run by a step and does not exist")
        elif not os.access(path, os.X_OK):
            problems.append(f"{script} is run directly and is not executable")

    for relative in ("export/UPSTREAM", "rust-toolchain.toml", "Cargo.lock"):
        if not (root / relative).is_file():
            problems.append(f"{relative} is read by a step or the cache key and is not in the repository")
    upstream = dict(line.split("=", 1) for line in read("export/UPSTREAM").splitlines()
                    if "=" in line and not line.startswith("#"))
    checkout = next((s for s in steps if s.get("name") == "Checkout the upstream core"), None)
    if checkout is None or checkout["with"].get("path") != "protocore" or upstream.get("path") != "../protocore":
        problems.append("the upstream core is not checked out at protocore, beside the repository, as "
                        "export/UPSTREAM's path expects")
    elif checkout["with"].get("fetch-depth") != 0:
        problems.append("the upstream checkout is shallow: the pin is a commit, not a tip")
    if "maturin==" not in commands:
        problems.append("maturin is not installed at a fixed version")

    gate_sh, matrix_sh = read("scripts/gate.sh"), read("scripts/gate_matrix.sh")
    gate_step = next((s["run"] for s in steps if s.get("id") == "gate"), "")
    if "GATE_LOG_DIR=target/gate" not in gate_step or "GATE_LOG_DIR" not in gate_sh or "GATE_LOG_DIR" not in matrix_sh:
        problems.append("GATE_LOG_DIR is not what the gate scripts read")
    if workflow.get("env", {}).get("GIT_NO_REPLACE_OBJECTS") != "1" or "GIT_NO_REPLACE_OBJECTS" not in gate_sh:
        problems.append("GIT_NO_REPLACE_OBJECTS is not set where the gate reads it")
    if not re.search(r'^echo "== gate =="$', gate_sh, re.M) or "== gate matrix ==" not in matrix_sh:
        problems.append("the summary cuts a block the gate scripts do not print")
    bench_step = next((s["run"] for s in steps if s.get("name") == "Bench"), "")
    if "target/gate/bench.log" not in bench_step or "== bench ==" not in bench_step \
            or "run bench " not in gate_sh or '"$LOG_DIR/bench.json"' not in gate_sh \
            or 'print("\\n== bench ==")' not in read("bench/bench_gate.py"):
        problems.append("the bench step reads a log or block the gate does not write")

    runner = read("export/scripts/run_upstream_tests.py")
    upload = next((s for s in steps if str(s.get("uses", "")).startswith("actions/upload-artifact")), None)
    for path in (upload["with"]["path"].split() if upload else []):
        name = Path(path).name
        written = {
            "gate-run.log": "gate-run.log" in commands,
            "bench.json": "bench.json" in gate_sh,
            "comparison.json": "comparison.json" in runner and "upstream-gate" in path,
            "gate-trace.jsonl": "gate-trace.jsonl" in runner and "upstream-gate" in path,
            "*.log": "\nrun " in gate_sh,
        }.get(name)
        if not written:
            problems.append(f"the job uploads {path}, which nothing in the gate writes")
    if 'GATE_DIR = REPO_ROOT / "target" / "upstream-gate"' not in runner:
        problems.append("the runner does not write to target/upstream-gate")

    for code, line in (("0", r'echo "gate PASS"'), ("3", r'echo "::warning::gate RED'), ("*", r'echo "::error::gate FAIL')):
        if not re.search(rf"^\s+{re.escape(code)}\) {line}", text, re.M):
            problems.append(f"the exit status {code} is not mapped as the gate defines it")
    for status in ("exit 0", "exit 1", "exit 3"):
        if status not in gate_sh:
            problems.append(f"scripts/gate.sh has no {status}")
    return problems


def main() -> int:
    try:
        import yaml  # noqa: F401
    except ImportError:
        print("workflow: PyYAML is not installed here; the workflow is not checked")
        return 0
    problems = check((REPO_ROOT / WORKFLOW).read_text(encoding="utf-8"))
    for line in problems:
        print(f"FAIL  {WORKFLOW}: {line}")
    if problems:
        return 1
    print(f"workflow: {WORKFLOW} parses; its scripts, files, matrix, logs and exit codes are the gate's")
    return 0


if __name__ == "__main__":
    sys.exit(main())
