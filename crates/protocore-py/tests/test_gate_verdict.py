# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The verdict of a whole upstream run (``upstream_verdict`` of
``run_upstream_tests.py``) and what the CI makes of it: RED (exit 3, a green
job) only for the states ``ACCEPTED_RED`` lists, FAIL (exit 1, a red job) for
everything else that is not a pass - through the real ``scripts/gate.sh`` and
``scripts/gate_ci.sh``."""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "export" / "scripts"))

import run_upstream_tests as runner  # noqa: E402

MUST = f"{runner.MUST_RUN_FILE}::test_must"
SHAPE = "tests/unit/test_shape.py::test_reads_source"
EXCEPTED = "tests/unit/test_patch.py::test_patches_python"
NEW = "tests/unit/test_example.py::test_new_regression"
SKIPPED = "tests/unit/test_example.py::test_skipped_on_both"

REFERENCE = {MUST: "skipped", SHAPE: "passed", EXCEPTED: "passed", NEW: "passed", SKIPPED: "skipped",
             "tests/unit/test_ok.py::test_ok": "passed"}


def _scenario(name: str) -> dict:
    """``upstream_verdict``'s arguments for one state of the wheel run."""
    result = {MUST: "passed", SHAPE: "passed", EXCEPTED: "passed", NEW: "passed", SKIPPED: "skipped",
              "tests/unit/test_ok.py::test_ok": "passed"}
    failure_class: dict[str, str] = {}
    honest: list[str] = []
    stubs: list[str] = []
    if name in ("accepted", "accepted+open"):
        result[SHAPE] = "source_shape"
        result[EXCEPTED] = "failed"
        failure_class[EXCEPTED] = "excepted"
    if name in ("open", "accepted+open"):
        result[NEW] = "failed"
        failure_class[NEW] = "open"
    if name == "error_open":
        result[NEW] = "error"
        failure_class[NEW] = "open"
    if name == "regression":
        result[NEW] = "spawned_python"
    if name == "stub":
        result[NEW] = "stub"
    if name == "skipped":
        result[NEW] = "skipped"
    if name == "must_run":
        result[MUST] = "skipped"
    if name == "facade_stub":
        stubs.append("protocore.runtime.query._tool_dispatcher")
    if name == "honest":
        honest.append("1 reference nodes missing on the wheel")
    return {"honest_problems": honest, "result": result, "reference_outcomes": REFERENCE, "must_run": [MUST],
            "failure_class": failure_class, "facade_stubs": stubs}


def test_a_pass_is_0() -> None:
    assert runner.upstream_verdict(**_scenario("pass")) == (0, [], [])


def test_only_the_accepted_states_are_red() -> None:
    status, failing, accepted = runner.upstream_verdict(**_scenario("accepted"))
    assert (status, failing) == (3, [])
    assert accepted == ["1 failed_excepted", "1 source_shape"]
    assert set(runner.ACCEPTED_RED) == {"source_shape", "failed_excepted", "facade_stand_ins"}


#: The ceiling the stand-in tests run the verdict with: above 0, so a
#: stand-in under it is a state the verdict can be seen to accept.
FIXTURE_CEILING = 3


@pytest.fixture
def ceiling(monkeypatch: pytest.MonkeyPatch) -> int:
    """``FACADE_STAND_IN_CEILING`` of a facade that still holds stand-ins."""
    monkeypatch.setattr(runner, "FACADE_STAND_IN_CEILING", FIXTURE_CEILING)
    return FIXTURE_CEILING


def test_the_facade_holds_no_stand_in() -> None:
    """The real ceiling: no stand-in is accepted, so any one fails the run."""
    assert runner.FACADE_STAND_IN_CEILING == 0
    status, failing, accepted = runner.upstream_verdict(**_scenario("facade_stub"))
    assert status == 1 and accepted == []
    assert any("1 stand-ins in the facade, more than FACADE_STAND_IN_CEILING 0" in line for line in failing)


def test_a_stand_in_no_node_ran_into_is_red_one_a_node_ran_into_fails(ceiling: int) -> None:
    assert runner.upstream_verdict(**_scenario("facade_stub")) == (
        3, [], [f"1 facade_stand_ins (ceiling {ceiling})"])
    scenario = _scenario("facade_stub")
    scenario["result"][NEW] = "stub"
    status, failing, _ = runner.upstream_verdict(**scenario)
    assert status == 1 and any("1 stub nodes" in line for line in failing)


@pytest.mark.parametrize(("name", "complaint"), [
    ("open", "1 failed or errors no native exception expects (open): " + NEW),
    ("error_open", "(open): " + NEW),
    ("accepted+open", "(open): " + NEW),
    ("regression", f"1 nodes the reference passes do not pass: {NEW} (spawned_python)"),
    ("stub", "1 stub nodes (they ran into a stand-in): " + NEW),
    ("skipped", "1 nodes skipped where the reference ran them: " + NEW),
    ("must_run", "1 must-run nodes did not pass"),
    ("honest", "1 reference nodes missing on the wheel"),
])
def test_anything_else_short_of_a_pass_fails(name: str, complaint: str) -> None:
    status, failing, _ = runner.upstream_verdict(**_scenario(name))
    assert status == 1
    assert any(complaint in line for line in failing), failing


FAKE_RUNNER = '''\
import json, os, sys
sys.path.insert(0, {scripts!r})
import run_upstream_tests as runner
scenario = json.loads(os.environ["SCENARIO"])
status, failing, accepted = runner.upstream_verdict(**scenario)
print("== upstream gate ==")
for line in failing:
    print("FAIL        " + line)
print("result      " + {{0: "PASS", 3: "RED (accepted only: " + ", ".join(accepted) + ")"}}.get(status, "FAIL"))
sys.exit(status)
'''


@pytest.fixture
def gate_tree(tmp_path: Path) -> Path:
    """A repository with the real gate.sh and gate_ci.sh whose upstream runner is ``upstream_verdict``."""
    tree = tmp_path / "repo"
    for relative in ("scripts/gate.sh", "scripts/gate_ci.sh", "export/UPSTREAM"):
        (tree / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / relative, tree / relative)
    scripts = tree / "export" / "scripts"
    scripts.mkdir(parents=True)
    (scripts / "clean_stale_extensions.py").write_text('print("no stale extensions")\n', encoding="utf-8")
    (scripts / "run_upstream_tests.py").write_text(FAKE_RUNNER.format(scripts=str(ROOT / "export" / "scripts")),
                                                   encoding="utf-8")
    (tree / ".gitignore").write_text("target/\n", encoding="utf-8")
    git = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
           "GIT_COMMITTER_EMAIL": "t@t", "PATH": os.environ["PATH"], "HOME": str(tmp_path)}
    for argv in (["init", "-q"], ["add", "-A"], ["commit", "-q", "-m", "tree"]):
        subprocess.run(["git", *argv], cwd=tree, env=git, check=True)
    return tree


def _job(tree: Path, name: str) -> subprocess.CompletedProcess:
    env = {"PATH": os.environ["PATH"], "HOME": str(tree.parent), "GATE_NO_PREPARE": "1",
           "GITHUB_STEP_SUMMARY": str(tree.parent / "summary.md"), "SCENARIO": json.dumps(_scenario(name))}
    return subprocess.run([str(tree / "scripts" / "gate_ci.sh"), "upstream"], cwd=tree, capture_output=True,
                          text=True, env=env)


@pytest.mark.parametrize("name", ["open", "regression", "stub", "must_run"])
def test_a_new_failure_makes_the_job_red(gate_tree: Path, name: str) -> None:
    done = _job(gate_tree, name)
    assert done.returncode == 1, done.stdout + done.stderr
    assert "::error::gate FAIL (upstream, exit 1)" in done.stdout
    assert "upstream tests   FAIL (exit 1" in done.stdout


def test_only_accepted_states_keep_the_job_green_with_the_red_block(gate_tree: Path) -> None:
    done = _job(gate_tree, "accepted")
    assert done.returncode == 0, done.stdout + done.stderr
    assert "::warning::gate RED" in done.stdout
    assert "result      RED (accepted only: 1 failed_excepted, 1 source_shape)" in done.stdout
    summary = (gate_tree.parent / "summary.md").read_text(encoding="utf-8")
    assert "## gate upstream (exit 3)" in summary and "RED (accepted only" in summary


def test_a_pass_is_a_green_job(gate_tree: Path) -> None:
    done = _job(gate_tree, "pass")
    assert done.returncode == 0, done.stdout + done.stderr
    assert "gate PASS" in done.stdout


def test_more_stand_ins_than_the_ceiling_fail(ceiling: int) -> None:
    scenario = _scenario("pass")
    scenario["facade_stubs"] = [f"protocore.m.name{i}" for i in range(ceiling)]
    status, failing, accepted = runner.upstream_verdict(**scenario)
    assert (status, failing) == (3, [])
    assert accepted == [f"{ceiling} facade_stand_ins (ceiling {ceiling})"]
    scenario["facade_stubs"].append("protocore.m.a_new_stand_in")
    status, failing, _ = runner.upstream_verdict(**scenario)
    assert status == 1
    assert any(f"more than FACADE_STAND_IN_CEILING {ceiling}" in line for line in failing)
