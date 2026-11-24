# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""How the jobs of one CI run on the self-hosted machine pass the wheels to each other
(``scripts/gate_container.sh --handoff``): by the run, by the trust class, and never half a copy."""
from __future__ import annotations

import os
import subprocess
import time
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / "scripts" / "gate_container.sh"


@pytest.fixture
def machine(tmp_path):
    built = tmp_path / "built"
    (built / "release").mkdir(parents=True)
    (built / "release" / "x.whl").write_bytes(b"wheel")
    (built / "manifest.json").write_text("{}")
    env = {**os.environ, "GATE_CI_CACHE_ROOT": str(tmp_path / "cache"), "GATE_CI_CLASS": "trusted", "GITHUB_RUN_ID": "7"}

    def handoff(*args, **overrides):
        return subprocess.run([str(SCRIPT), "--handoff", *args], capture_output=True, text=True,
                              env={**env, **overrides})

    return tmp_path, built, handoff


def test_a_directory_put_by_one_job_is_taken_by_the_next_of_the_same_run(machine):
    tmp_path, built, handoff = machine
    assert handoff("get", "wheels-x86_64", str(tmp_path / "taken")).returncode == 1
    assert handoff("put", "wheels-x86_64", str(built)).returncode == 0
    taken = tmp_path / "taken"
    done = handoff("get", "wheels-x86_64", str(taken))
    assert done.returncode == 0, done.stderr
    assert (taken / "release" / "x.whl").read_bytes() == b"wheel" and (taken / "manifest.json").exists()


def test_another_run_another_name_and_another_trust_class_find_nothing(machine):
    tmp_path, built, handoff = machine
    assert handoff("put", "wheels-x86_64", str(built)).returncode == 0
    assert handoff("get", "wheels-x86_64", str(tmp_path / "t1"), GITHUB_RUN_ID="8").returncode == 1
    assert handoff("get", "wheels-aarch64", str(tmp_path / "t2")).returncode == 1
    assert handoff("get", "wheels-x86_64", str(tmp_path / "t3"), GATE_CI_CLASS="pr").returncode == 1
    assert not (tmp_path / "t3" / "release").exists()


def test_a_put_again_replaces_what_the_run_kept_and_leaves_no_staging_directory(machine):
    tmp_path, built, handoff = machine
    assert handoff("put", "wheels-x86_64", str(built)).returncode == 0
    (built / "release" / "x.whl").write_bytes(b"newer")
    (built / "release" / "y.whl").write_bytes(b"other")
    assert handoff("put", "wheels-x86_64", str(built)).returncode == 0
    kept = tmp_path / "cache" / "trusted" / "handoff"
    assert sorted(p.name for p in kept.iterdir()) == ["7"]
    assert handoff("get", "wheels-x86_64", str(tmp_path / "taken")).returncode == 0
    assert (tmp_path / "taken" / "release" / "x.whl").read_bytes() == b"newer"


def test_what_a_day_old_run_left_is_removed_by_the_next_put(machine):
    tmp_path, built, handoff = machine
    assert handoff("put", "wheels-x86_64", str(built), GITHUB_RUN_ID="6").returncode == 0
    old = tmp_path / "cache" / "trusted" / "handoff" / "6"
    stale = time.time() - 3 * 86400
    os.utime(old, (stale, stale))
    assert handoff("put", "wheels-x86_64", str(built)).returncode == 0
    assert sorted(p.name for p in old.parent.iterdir()) == ["7"]


@pytest.mark.parametrize("args", [("put", "../x", "d"), ("peek", "wheels-x86_64", "d"), ("get", "wheels-x86_64"),
                                  ("put", "wheels-x86_64", "/nonexistent-dir")])
def test_a_wrong_call_is_refused(machine, args):
    _, _, handoff = machine
    assert handoff(*args).returncode == 2


def test_without_a_run_there_is_nothing_to_hand_over(machine):
    tmp_path, built, handoff = machine
    done = handoff("put", "wheels-x86_64", str(built), GITHUB_RUN_ID="")
    assert done.returncode == 2 and "GITHUB_RUN_ID" in done.stderr
