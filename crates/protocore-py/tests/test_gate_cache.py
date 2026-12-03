# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the gate keeps between runs (wheels, the reference result) and how it
cuts the wheel run into shards: the keys change with what they are a function
of and with nothing else."""
from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = ROOT / "export" / "scripts"


def _load(name: str):
    sys.path.insert(0, str(SCRIPTS))
    try:
        spec = importlib.util.spec_from_file_location(f"_gate_test_{name}", SCRIPTS / f"{name}.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module
    finally:
        sys.path.remove(str(SCRIPTS))


def _git(repo: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
                   check=True, capture_output=True)


@pytest.fixture
def tree(tmp_path, monkeypatch):
    """A small git tree with the shape of this repository's top level, and a cache of its own."""
    repo = tmp_path / "repo"
    for name, text in (("crates/a/src/lib.rs", "fn a() {}"), ("python/protocore/__init__.py", ""),
                       ("crates/a/tests/t.rs", "x"), ("docs/n.md", "x"), ("export/x.py", "x"), ("scripts/g.sh", "x"), ("bench/b.py", "x"),
                       ("Cargo.toml", "[workspace]"), ("Cargo.lock", "x"), ("pyproject.toml", "x"),
                       ("rust-toolchain.toml", "x"), ("README.md", "x"), ("README.en.md", "x")):
        path = repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    _git(repo.parent, "init", "-q", str(repo))
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", "t")
    monkeypatch.setenv("PROTOCORE_GATE_CACHE", str(tmp_path / "cache"))
    monkeypatch.delenv("GATE_FRESH", raising=False)
    build = _load("_gate_build")
    monkeypatch.setattr(build, "REPO_ROOT", repo)
    return repo, build


def _commit(repo: Path, relative: str, text: str) -> None:
    path = repo / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", relative)


def test_a_wheel_is_keyed_by_the_files_it_is_made_of(tree):
    repo, build = tree

    def key(features="gate"):
        return build.wheel_key("gate", features, "3.12.13")[0]

    first = key()
    assert first is not None
    # What cannot reach a wheel does not move the key.
    for relative in ("docs/n.md", "export/x.py", "scripts/g.sh", "bench/b.py", "README.md", "crates/a/tests/t.rs",
                     "crates/a/benches/new.rs"):
        _commit(repo, relative, "changed " + relative)
        assert key() == first, relative
    # What can does.
    for index, relative in enumerate(("crates/a/src/lib.rs", "python/protocore/__init__.py", "Cargo.toml",
                                      "Cargo.lock", "pyproject.toml", "rust-toolchain.toml",
                                      "README.en.md", "brand/new/input.txt")):
        before = key()
        _commit(repo, relative, f"changed {index}")
        assert key() != before, relative
    # The profile does.
    assert key("gate") != key(None)
    assert build.wheel_key("release", "gate", "3.12.13")[0] != key("gate")
    assert build.wheel_key("gate", "gate", "3.13.12")[0] != key("gate")


@pytest.mark.parametrize("variable", ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_PROFILE_RELEASE_LTO",
                                      "CARGO_BUILD_TARGET", "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
                                      "RUSTC_WRAPPER", "RUSTUP_TOOLCHAIN", "MATURIN_PEP517_ARGS", "PYO3_PYTHON",
                                      "PROTOCORE_ANYTHING", "CFLAGS", "SOURCE_DATE_EPOCH"])
def test_the_build_environment_is_in_the_key(tree, monkeypatch, variable):
    _, build = tree
    for name in list(__import__("os").environ):
        if name.startswith(build.BUILD_ENV_PREFIXES):
            monkeypatch.delenv(name)
    before = build.wheel_key("gate", None, "3.12.13")[0]
    monkeypatch.setenv(variable, "one")
    one = build.wheel_key("gate", None, "3.12.13")[0]
    monkeypatch.setenv(variable, "two")
    assert before != one != build.wheel_key("gate", None, "3.12.13")[0]


@pytest.mark.parametrize("variable", ["CARGO_BUILD_JOBS", "CARGO_TARGET_DIR", "CARGO_HOME", "CARGO_INCREMENTAL",
                                      "PROTOCORE_GATE_CACHE", "PROTOCORE_PINNED_DIR", "PROTOCORE_PINNED_TREE",
                                      "HOME_SOMETHING"])
def test_what_only_says_where_things_are_kept_is_not_in_the_key(tree, monkeypatch, variable):
    _, build = tree
    before = build.wheel_key("gate", None, "3.12.13")[0]
    monkeypatch.setenv(variable, "/elsewhere")
    assert build.wheel_key("gate", None, "3.12.13")[0] == before


@pytest.mark.parametrize("tool", ["rustc", "cargo", "maturin"])
def test_the_versions_of_the_compiler_and_maturin_are_in_the_key(tree, monkeypatch, tool):
    _, build = tree
    real = build._tool
    key = lambda: build.wheel_key("gate", None, "3.12.13")[0]  # noqa: E731
    before = key()
    monkeypatch.setattr(build, "_tool", lambda *argv: "changed 9.9.9" if argv[0] == tool else real(*argv))
    assert key() != before


def test_a_tree_with_an_uncommitted_input_has_no_key(tree, monkeypatch):
    repo, build = tree
    assert build.wheel_key("gate", None, "3.12.13")[0] is not None
    # Any path git reports makes a tree that is not a commit: no key, whether or not it is an input.
    for relative in ("docs/n.md", "crates/a/tests/t.rs", "crates/a/src/lib.rs", "python/protocore/__init__.py",
                     "Cargo.lock"):
        (repo / relative).write_text("edited")
        key, why = build.wheel_key("gate", None, "3.12.13")
        assert key is None and relative in why[0], relative
        _git(repo, "checkout", "--", relative)
        assert build.wheel_key("gate", None, "3.12.13")[0] is not None
    (repo / "crates" / "a" / "src" / "new.rs").write_text("untracked")
    assert build.wheel_key("gate", None, "3.12.13")[0] is None
    (repo / "crates" / "a" / "src" / "new.rs").unlink()
    monkeypatch.setenv("GATE_FRESH", "1")
    assert build.wheel_key("gate", None, "3.12.13")[0] is None


def test_a_wheel_is_built_once_per_key_and_kept(tree):
    repo, build = tree
    built: list[Path] = []

    def make(out_dir: Path) -> Path:
        built.append(out_dir)
        wheel = out_dir / "p-1-cp312-abi3-linux.whl"
        wheel.write_text(f"wheel {len(built)}")
        return wheel

    lines: list[str] = []
    wheel, how = build.obtain("gate", None, "3.12.13", make, lines.append)
    assert how == "built" and len(built) == 1
    again, how = build.obtain("gate", None, "3.12.13", make, lines.append)
    assert how == "reused" and again == wheel and len(built) == 1
    _commit(repo, "docs/n.md", "docs only")
    assert build.obtain("gate", None, "3.12.13", make, lines.append)[1] == "reused"
    _commit(repo, "crates/a/src/lib.rs", "fn b() {}")
    third, how = build.obtain("gate", None, "3.12.13", make, lines.append)
    assert how == "built" and third != wheel and len(built) == 2
    # The kinds do not share a wheel.
    assert build.obtain("release", None, "3.12.13", make, lines.append)[1] == "built"
    # Only the newest few of a kind are kept.
    for n in range(4):
        _commit(repo, "crates/a/src/lib.rs", f"fn n{n}() {{}}")
        build.obtain("gate", None, "3.12.13", make, lines.append)
    kept = [p for p in (build.cache_root() / "wheels" / "gate").iterdir() if p.is_dir()]
    assert len(kept) == build.KEEP


def test_a_wheel_of_a_tree_with_no_key_is_built_every_time_and_not_kept(tree):
    repo, build = tree
    (repo / "crates" / "a" / "src" / "lib.rs").write_text("fn dirty() {}")
    count = []

    def make(out_dir: Path) -> Path:
        count.append(1)
        wheel = out_dir / "p-1-cp312-abi3-linux.whl"
        wheel.write_text("w")
        return wheel

    assert build.obtain("gate", None, "3.12.13", make, lambda line: None)[1] == "built, not kept"
    assert build.obtain("gate", None, "3.12.13", make, lambda line: None)[1] == "built, not kept"
    assert len(count) == 2
    assert not list((build.cache_root() / "wheels" / "gate").glob("*/ok"))


# --- the reference result ----------------------------------------------------

@pytest.fixture
def runner(tmp_path, monkeypatch):
    monkeypatch.setenv("PROTOCORE_GATE_CACHE", str(tmp_path / "cache"))
    monkeypatch.delenv("GATE_FRESH", raising=False)
    # In a CI container this names the real cache of the reference results: a test never writes there.
    monkeypatch.delenv("GATE_REFERENCE_CACHE", raising=False)
    monkeypatch.delenv("GATE_CONTAINER_IMAGE", raising=False)
    sys.path.insert(0, str(SCRIPTS))
    try:
        module = _load("run_upstream_tests")
    finally:
        sys.path.remove(str(SCRIPTS))
    monkeypatch.setattr(module, "GATE_DIR", tmp_path / "upstream-gate")
    return module


ENV = {"python": "3.12.13", "lock_sha256": "l" * 64}


def _result(outcome: str) -> dict:
    return {"collected": ["tests/a.py::t"], "outcomes": {"tests/a.py::t": outcome}, "collection_errors": {},
            "params": {}}


def _fake_environment(runner, monkeypatch, outcome: str, calls: list) -> None:
    def fake_pytest(py, env, root, mode, tests, extra, name=None, output=None):
        calls.append(tests)
        return _result(outcome)

    monkeypatch.setattr(runner, "_make_venv", lambda venv, python, extra: venv / "bin" / "python")
    monkeypatch.setattr(runner, "_clean_env", lambda venv: {})
    monkeypatch.setattr(runner, "_versions", lambda py, env: "versions")
    monkeypatch.setattr(runner, "_pytest", fake_pytest)
    monkeypatch.setattr(runner, "_ensure_reference_venv", lambda *args: None)


def test_the_reference_result_is_reused_and_a_change_of_its_key_makes_it_again(runner, tmp_path, monkeypatch):
    calls: list = []
    _fake_environment(runner, monkeypatch, "passed", calls)
    (tmp_path / "root").mkdir()
    venv = tmp_path / "venv"
    venv.mkdir()
    cache = tmp_path / "upstream-gate" / "reference-cache-x.json"

    def get(sha="a" * 40, tests=("tests/a.py",), fresh=False, env=ENV):
        return runner._obtain_reference(tmp_path / "root", sha, list(tests), False, env, venv, cache, fresh=fresh)

    get()
    get()
    assert len(calls) == 1, "the same key is not run again"
    get(sha="b" * 40)
    assert len(calls) == 2, "another pin"
    get(sha="b" * 40, tests=("tests/b.py",))
    assert len(calls) == 3, "other test paths"
    other_lock = {**ENV, "lock_sha256": "m" * 64}
    get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
    assert len(calls) == 4, "another lock"
    get(sha="b" * 40, tests=("tests/b.py",), env=other_lock, fresh=True)
    assert len(calls) == 5, "asked for again"
    # A plugin that changed is another key.
    monkeypatch.setattr(runner, "_sha256", lambda path: "other" if path.name == "_gate_plugin.py" else "same")
    get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
    assert len(calls) == 6, "another plugin"
    # So is a changed export/UPSTREAM, and a changed reference-environment file.
    monkeypatch.setattr(runner, "_sha256", lambda path: "other" if path.name == "_gate_plugin.py" else
                        "u2" if path.name == "UPSTREAM" else "same")
    get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
    assert len(calls) == 7, "another export/UPSTREAM"
    monkeypatch.setattr(runner, "_sha256", lambda path: "other" if path.name == "_gate_plugin.py" else
                        "u2" if path.name == "UPSTREAM" else "e2" if path.name == "reference_env.toml" else "same")
    get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
    assert len(calls) == 8, "another reference_env.toml"
    get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
    assert len(calls) == 8, "and the new key is kept"
    # The runner sets the command line, the environment and what counts as reproduced; the module that
    # makes the pinned tree sets what the run reads. Each is a key of its own: the result is kept for the
    # files as they are, and made again when only that file changed.
    for changed in ("run_upstream_tests.py", "_upstream.py"):
        monkeypatch.setattr(runner, "_sha256", lambda path: "same")
        get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
        before = len(calls)
        get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
        assert len(calls) == before, "the files as they were"
        monkeypatch.setattr(runner, "_sha256", lambda path, changed=changed: "r2" if path.name == changed else "same")
        get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
        assert len(calls) == before + 1, f"another {changed}"
        get(sha="b" * 40, tests=("tests/b.py",), env=other_lock)
        assert len(calls) == before + 1, f"and {changed} as it is now is kept"


def test_a_reference_that_does_not_reproduce_is_not_kept(runner, tmp_path, monkeypatch):
    calls: list = []
    _fake_environment(runner, monkeypatch, "failed", calls)
    (tmp_path / "root").mkdir()
    venv = tmp_path / "venv"
    venv.mkdir()
    cache = tmp_path / "upstream-gate" / "reference-cache.json"
    for _ in range(2):
        runner._obtain_reference(tmp_path / "root", "a" * 40, ["tests/a.py"], False, ENV, venv, cache)
    assert len(calls) == 2 and not cache.exists()


def test_the_reference_venv_is_made_again_only_when_it_is_not_the_one_needed(runner, tmp_path, monkeypatch):
    made = []

    def make(venv, python, extra):
        made.append(extra)
        (venv / "bin").mkdir(parents=True, exist_ok=True)
        (venv / "bin" / "python").write_text("")
        return venv / "bin" / "python"

    monkeypatch.setattr(runner, "_make_venv", make)
    venv = tmp_path / "venv"
    root = tmp_path / "root"
    runner._ensure_reference_venv(venv, root, "a" * 40, ENV)
    runner._ensure_reference_venv(venv, root, "a" * 40, ENV)
    assert len(made) == 1
    runner._ensure_reference_venv(venv, root, "b" * 40, ENV)
    runner._ensure_reference_venv(venv, tmp_path / "elsewhere", "b" * 40, ENV)
    runner._ensure_reference_venv(venv, tmp_path / "elsewhere", "b" * 40, {**ENV, "python": "3.13.12"})
    assert len(made) == 4
    assert json.loads((venv / "gate-venv.json").read_text())["python"] == "3.13.12"


# --- the shards --------------------------------------------------------------

@pytest.fixture
def shards():
    return _load("_gate_shards")


def test_the_files_are_shared_by_cost_and_every_file_runs_once(shards):
    files = [f"tests/t{i:03}.py" for i in range(100)]
    cost = {f: (i % 7) + 0.5 for i, f in enumerate(files)}
    config = {"shards": 4, "quiet": ["tests/t005.py", "tests/t050.py"],
              "together": [["tests/t001.py", "tests/t090.py"]]}
    shares, quiet = shards.plan(files, cost, config, 4)
    assert quiet == ["tests/t005.py", "tests/t050.py"]
    assert sorted(sum(shares, []) + quiet) == files
    assert any({"tests/t001.py", "tests/t090.py"} <= set(share) for share in shares)
    weights = [sum(cost[f] for f in share) for share in shares]
    assert max(weights) - min(weights) < 8, weights
    assert all(share == sorted(share) for share in shares), "a share keeps the suite's order"
    assert shards.plan(files, cost, config, 4) == (shares, quiet), "the plan is the same every time"


def test_a_small_run_or_one_shard_stays_in_one_process(shards):
    files = [f"tests/t{i}.py" for i in range(20)]
    config = {"shards": 4, "quiet": ["tests/t3.py"], "together": []}
    assert shards.plan(files, {}, config, 4) == ([files], [])
    many = [f"tests/t{i:03}.py" for i in range(400)]
    assert shards.plan(many, {}, config, 1) == ([many], [])


def test_the_summaries_of_the_shards_are_one_summary(shards):
    one = {"collected": ["a::1"], "outcomes": {"a::1": "passed"}, "problems": ["same", "mine"],
           "fixture_taint": [("f", "x")], "swapped": {"mode": "none", "replaced": 2, "names": ["m.a", "m.b"]},
           "touched_stub": ["a::1"], "unbuilt_hits": 3, "status": 0, "exitstatus": 0, "durations": {"a::1": 0.1}}
    two = {"collected": ["b::1"], "outcomes": {"b::1": "failed"}, "problems": ["same"],
           "fixture_taint": [("f", "x"), ("g", "y")],
           "swapped": {"mode": "none", "replaced": 2, "names": ["m.b", "m.c"]},
           "unbuilt_hits": 4, "status": 1, "exitstatus": 1, "durations": {"b::1": 0.2}}
    merged = shards.merge([one, two])
    assert merged["collected"] == ["a::1", "b::1"]
    assert merged["outcomes"] == {"a::1": "passed", "b::1": "failed"}
    assert merged["problems"] == ["same", "mine"]
    assert merged["fixture_taint"] == [("f", "x"), ("g", "y")]
    assert merged["swapped"]["replaced"] == 3 and merged["swapped"]["names"] == ["m.a", "m.b", "m.c"]
    assert merged["touched_stub"] == ["a::1"] and merged["unbuilt_hits"] == 7 and merged["status"] == 1
    assert merged["durations"] == {"a::1": 0.1, "b::1": 0.2}


def test_the_number_of_shards_comes_from_the_file_or_the_environment(shards, monkeypatch):
    monkeypatch.delenv("GATE_SHARDS", raising=False)
    assert shards.shard_count({"shards": 4}) == 4
    monkeypatch.setenv("GATE_SHARDS", "1")
    assert shards.shard_count({"shards": 4}) == 1
    monkeypatch.setenv("GATE_SHARDS", "many")
    with pytest.raises(SystemExit):
        shards.shard_count({"shards": 4})


def test_the_shards_file_is_valid(shards):
    config = shards.load_config()
    assert config["shards"] >= 1
    for path in config["quiet"]:
        assert path.startswith("tests/") and path.endswith(".py")


def test_the_binding_tests_run_on_workers_and_the_quiet_files_alone_with_one_summary_line(runner, monkeypatch, tmp_path):
    seen: list[list[str]] = []

    def fake_run(cmd, **kwargs):
        seen.append(cmd)
        if "-n" in cmd:
            return subprocess.CompletedProcess(cmd, 0, "....\n2743 passed, 2 skipped in 100.50s (0:01:40)\n", "")
        return subprocess.CompletedProcess(cmd, 0, "..\n1 passed in 3.00s\n", "")

    monkeypatch.setattr(runner.subprocess, "run", fake_run)
    monkeypatch.setattr(runner, "GATE_DIR", tmp_path)
    monkeypatch.delenv("GATE_BINDING_JOBS", raising=False)
    done = runner._binding_tests(Path("/venv/bin/python"), {}, tmp_path)
    assert done.returncode == 0
    assert done.stdout.strip().splitlines()[-1] == "2744 passed, 2 skipped in 103.50s (0:01:43)"
    workers, alone = seen
    assert workers[workers.index("-n") + 1] == "4" and any(a.startswith("--ignore=") and a.endswith("test_rt_gil.py")
                                                            for a in workers)
    assert "-n" not in alone and any(a.endswith("test_rt_gil.py") for a in alone)
    # One worker is one process over the whole directory, as before.
    seen.clear()
    monkeypatch.setenv("GATE_BINDING_JOBS", "1")
    runner._binding_tests(Path("/venv/bin/python"), {}, tmp_path)
    assert len(seen) == 1 and "-n" not in seen[0] and not any(a.startswith("--ignore=") for a in seen[0])


def test_a_failure_of_the_quiet_run_fails_the_binding_run(runner, monkeypatch, tmp_path):
    def fake_run(cmd, **kwargs):
        if "-n" in cmd:
            return subprocess.CompletedProcess(cmd, 0, "1 passed in 1.00s\n", "")
        return subprocess.CompletedProcess(cmd, 1, "FAILED t.py::t - boom\n1 failed in 1.00s\n", "")

    monkeypatch.setattr(runner.subprocess, "run", fake_run)
    monkeypatch.setattr(runner, "GATE_DIR", tmp_path)
    monkeypatch.delenv("GATE_BINDING_JOBS", raising=False)
    done = runner._binding_tests(Path("/venv/bin/python"), {}, tmp_path)
    assert done.returncode == 1
    assert "FAILED t.py::t - boom" in done.stdout
    assert done.stdout.strip().splitlines()[-1].startswith("1 failed, 1 passed in 2.00s")


def test_runs_that_go_together_take_turns_for_what_must_run_alone(runner):
    import threading
    import time

    turns = runner.QuietTurns(2)
    events: list[str] = []

    def party(name: str, side_by_side: float):
        time.sleep(side_by_side)
        events.append(f"{name} side by side done")
        turns.run(lambda: (events.append(f"{name} alone start"), time.sleep(0.05), events.append(f"{name} alone end")))

    threads = [threading.Thread(target=party, args=("a", 0.0)), threading.Thread(target=party, args=("b", 0.2))]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    firsts = [e for e in events if "side by side" in e]
    assert events[:2] == firsts, "nobody starts alone before both have arrived"
    alone = [e for e in events if "alone" in e]
    assert [e.split()[2] for e in alone] == ["start", "end", "start", "end"], "one at a time"


def test_a_party_that_fails_frees_the_others(runner):
    turns = runner.QuietTurns(2)
    turns.abort()
    assert turns.run(lambda: "ran") == "ran"


def test_the_release_wheel_has_no_quiet_part_but_arrives_for_the_turns(runner, monkeypatch, tmp_path):
    seen: list[list[str]] = []

    def fake_run(cmd, **kwargs):
        seen.append(cmd)
        return subprocess.CompletedProcess(cmd, 0, "5 passed in 1.00s\n", "")

    class Turns:
        arrived = 0

        def run(self, fn):
            self.arrived += 1
            return fn()

    turns = Turns()
    monkeypatch.setattr(runner.subprocess, "run", fake_run)
    monkeypatch.setattr(runner, "GATE_DIR", tmp_path)
    monkeypatch.delenv("GATE_BINDING_JOBS", raising=False)
    runner._binding_tests(Path("/venv/bin/python"), {}, tmp_path, turns, release=True)
    assert len(seen) == 1 and "-n" in seen[0] and not any(a.startswith("--ignore=") for a in seen[0])
    assert turns.arrived == 1


# --- exceptions nobody needs, and how the nodes were shared out --------------

EXCEPTIONS = {
    "tests/a.py::fails": ("context", "r", "s", "assert 1 == 2"),
    "tests/a.py::passes": ("context", "r", "s", "assert 3 == 4"),
    "tests/a.py::waits": ("context", "r", "s", "assert 5 == 6"),
    "tests/b.py::other_area": ("tools", "r", "s", "assert 7 == 8"),
}


def test_a_native_exception_on_a_node_that_passes_is_stale_and_one_on_a_stub_is_kept(runner):
    result = {"tests/a.py::fails": "failed", "tests/a.py::passes": "passed", "tests/a.py::waits": "stub"}
    stale, on_stub, kept = runner._exception_classes(result, EXCEPTIONS)
    assert stale == ["tests/a.py::passes"] and kept == []
    assert on_stub == ["tests/a.py::waits"]
    # A node this run did not run (another area's subset) is not judged.
    assert "tests/b.py::other_area" not in stale + on_stub + kept
    assert runner._exception_classes({**result, "tests/a.py::passes": "failed"}, EXCEPTIONS)[0] == []


EITHER = {"tests/a.py::passes": 15, "tests/a.py::fails": 15}


def test_an_exception_of_outcome_either_on_a_node_that_passes_is_kept_not_stale(runner):
    result = {"tests/a.py::passes": "passed", "tests/a.py::fails": "failed", "tests/a.py::waits": "stub"}
    stale, on_stub, kept = runner._exception_classes(result, EXCEPTIONS, either=EITHER)
    assert stale == [] and kept == [] and on_stub == ["tests/a.py::waits"]
    assert runner._either_kept(result, EITHER) == ["tests/a.py::passes"]
    # The node that is not in the run is not listed, and the failing one is not "kept".
    assert runner._either_kept({"tests/a.py::fails": "failed"}, EITHER) == []
    assert runner._either_kept({}, EITHER) == []


def test_an_exception_without_the_key_on_a_node_that_passes_is_still_stale_beside_an_either_one(runner):
    result = {"tests/a.py::passes": "passed", "tests/a.py::fails": "passed"}
    stale, _on_stub, kept = runner._exception_classes(result, EXCEPTIONS, either={"tests/a.py::passes": 15})
    assert stale == ["tests/a.py::fails"] and kept == []
    assert runner._either_kept(result, {"tests/a.py::passes": 15}) == ["tests/a.py::passes"]


def test_a_failure_of_an_either_exception_is_judged_by_its_expect(runner):
    node = "tests/a.py::fails"
    entry = {node: ("stream", "r", "s", "assert 1 == 2")}
    wheel = {"outcomes": {node: "failed"}, "touched_stub": [], "stub_reasons": {},
             "failure_text": {node: "assert 3 == 4"}}
    # A failure that does not hold the expect is open, the key does not excuse it.
    assert runner._judge_failures(wheel, entry) == {"stub": [], "excepted": [], "open": [node]}
    assert "not with the exception's expect" in wheel["failure_reasons"][node]
    # One that holds it is excepted, as for any exception.
    wheel["failure_text"][node] = "E assert 1 == 2"
    assert runner._judge_failures(wheel, entry)["excepted"] == [node]


def test_an_exception_the_monkeypatch_scan_requires_is_not_stale_though_its_node_passes(runner):
    result = {"tests/a.py::passes": "passed", "tests/a.py::fails": "passed"}
    stale, on_stub, kept = runner._exception_classes(result, EXCEPTIONS, {"tests/a.py::passes"})
    assert stale == ["tests/a.py::fails"] and kept == ["tests/a.py::passes"] and on_stub == []


def test_the_scan_requires_the_nodes_of_its_native_and_host_sites(runner, monkeypatch, tmp_path):
    scan = tmp_path / "monkeypatch.toml"
    scan.write_text(
        '[[site]]\nclass = "native"\nnodes = ["a::1"]\n[[site]]\nclass = "host"\nnodes = ["a::2"]\n'
        '[[site]]\nclass = "port"\nnodes = ["a::3"]\n[[site]]\nclass = "refused"\nnodes = ["a::4"]\n')
    monkeypatch.setattr(runner, "MONKEYPATCH_SCAN", scan)
    assert runner._scan_requires() == {"a::1", "a::2"}
    # The committed scan: every node it requires has an exception, so the two ledgers agree on what it names
    # (none, once every native and host site is reached).
    monkeypatch.setattr(runner, "MONKEYPATCH_SCAN", ROOT / "export" / "gate" / "monkeypatch.toml")
    excepted = {node for path in (ROOT / "export" / "gate" / "native_exceptions.d").glob("*.toml")
                for entry in tomllib.loads(path.read_text(encoding="utf-8")).get("exceptions", [])
                for node in entry["tests"]}
    assert runner._scan_requires() <= excepted


def test_the_stale_exception_makes_the_unit_verdict_fail(runner, monkeypatch, tmp_path):
    # The runner puts a stale exception among the run's problems; a unit gate with a problem is a FAIL.
    monkeypatch.setattr(runner, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(runner, "GATE_DIR", tmp_path / "target" / "upstream-gate")
    (tmp_path / "target" / "upstream-gate").mkdir(parents=True)
    kwargs = dict(result={"tests/a.py::passes": "passed"}, extra=[], reference={"outcomes": {"tests/a.py::passes": "passed"}},
                  wheel={"collection_errors": {}, "source_reads": {}, "stub_reasons": {}}, facts={"stubs": []},
                  must_run=[], failure_class={}, exceptions=EXCEPTIONS, areas_of_module={}, tests=["tests/a.py"])
    problems = ["1 native exceptions sit on nodes that pass (stale): remove them from export/gate/native_exceptions.d"]
    assert runner._unit_verdict("context", honest_problems=problems, **kwargs) == 1
    assert runner._unit_verdict("context", honest_problems=[], **kwargs) in (0, 3)


def test_the_plan_that_loses_or_repeats_a_file_is_a_problem(shards):
    files = ["tests/a.py", "tests/b.py", "tests/c.py"]
    assert shards.partition_problems(files, [["tests/a.py"], ["tests/b.py"]], ["tests/c.py"]) == []
    assert "no shard" in shards.partition_problems(files, [["tests/a.py"], ["tests/b.py"]], [])[0]
    assert "more than one shard" in shards.partition_problems(files, [["tests/a.py", "tests/b.py"], ["tests/b.py"]],
                                                               ["tests/c.py"])[0]
    assert "not the run's" in shards.partition_problems(files, [files, ["tests/z.py"]], [])[0]


def test_a_node_that_ran_twice_or_in_no_shard_fails_the_run(shards):
    assert shards.duplicated(["a::1", "b::1", "a::1", "c::1", "a::1"]) == ["a::1"]
    clean = {"partition": [], "duplicates": []}
    assert shards.report_problems(clean, 0) == []
    assert "ran in more than one shard" in shards.report_problems({**clean, "duplicates": ["a::1"]}, 0)[0]
    assert "ran in no shard" in shards.report_problems(clean, 2)[0]
    assert shards.report_problems({"partition": ["1 test files in no shard: x"], "duplicates": []}, 0)


def test_the_merged_summary_of_the_shards_says_how_the_nodes_were_shared(runner, shards, monkeypatch, tmp_path):
    files = [f"tests/t{i:02}.py" for i in range(40)]
    collected = [f"{f}::t" for f in files]

    class Env(dict):
        pass

    envs = [{"venv": tmp_path, "py": tmp_path, "env": {}, "site": tmp_path, "reports": tmp_path} for _ in range(2)]

    def fake(py, env, root, mode, paths, extra, name=None, output=None):
        return {"collected": [f"{f}::t" for f in paths] + (["tests/t00.py::t"] if name and name.endswith("shard1") else []),
                "outcomes": {}, "collection_errors": {}, "problems": []}

    monkeypatch.setattr(runner, "_pytest_all", fake)
    monkeypatch.setattr(runner, "_install_child_hook", lambda *a, **k: tmp_path / "pointer.json")
    monkeypatch.setattr(runner._gate_shards, "MIN_FILES_PER_SHARD", 5)
    sh = runner.Shards(envs, {"shards": 2, "quiet": ["tests/t01.py"], "together": [], "binding_quiet": []}, {})
    merged = runner._run_on_wheel(sh, tmp_path, ["tests"], files, {}, None)
    report = merged["shard_report"]
    assert report["shards"] == 2 and report["alone"] is True and report["files"] == 40
    assert report["partition"] == []
    # shard 1 reported a node of a file that belongs to the other shard: it ran twice, and the run says so
    assert report["duplicates"] == ["tests/t00.py::t"]
    assert sorted(set(merged["collected"])) == sorted(collected)


def test_the_reference_result_outlives_the_target_directory_that_held_it(runner, tmp_path, monkeypatch):
    """On the CI the runner empties ``target/`` when its disk is over the cap: the result is kept beside it, by the
    same key, and a key that changed is made again whatever the kept copy holds."""
    calls: list = []
    _fake_environment(runner, monkeypatch, "passed", calls)
    kept = tmp_path / "kept"
    monkeypatch.setenv("GATE_REFERENCE_CACHE", str(kept))
    (tmp_path / "root").mkdir()
    venv = tmp_path / "venv"
    venv.mkdir()
    cache = tmp_path / "upstream-gate" / "reference-cache.json"

    def get(sha="a" * 40, env=ENV):
        return runner._obtain_reference(tmp_path / "root", sha, ["tests/a.py"], False, env, venv, cache)

    get()
    assert len(calls) == 1 and cache.exists()
    assert [p.name for p in kept.iterdir()] == ["upstream-gate--reference-cache.json"]
    cache.unlink()  # the runner emptied target/
    get()
    assert len(calls) == 1, "the kept copy answers: same key"
    assert cache.exists(), "and target/ has it again"
    cache.unlink()
    get(sha="b" * 40)
    assert len(calls) == 2, "another pin: the kept copy is for the first"
    cache.unlink()
    get(sha="b" * 40, env={**ENV, "lock_sha256": "m" * 64})
    assert len(calls) == 3, "another lock"
    monkeypatch.setenv("GATE_CONTAINER_IMAGE", "image-b")
    cache.unlink()
    get(sha="b" * 40, env={**ENV, "lock_sha256": "m" * 64})
    assert len(calls) == 4, "another image"
    cache.unlink()
    runner._obtain_reference(tmp_path / "root", "b" * 40, ["tests/a.py"], False, {**ENV, "lock_sha256": "m" * 64},
                             venv, cache, fresh=True)
    assert len(calls) == 5, "asked for again"


def test_a_reference_that_does_not_reproduce_is_not_kept_beside_target_either(runner, tmp_path, monkeypatch):
    calls: list = []
    _fake_environment(runner, monkeypatch, "failed", calls)
    kept = tmp_path / "kept"
    monkeypatch.setenv("GATE_REFERENCE_CACHE", str(kept))
    (tmp_path / "root").mkdir()
    venv = tmp_path / "venv"
    venv.mkdir()
    cache = tmp_path / "upstream-gate" / "reference-cache.json"
    kept.mkdir()
    (kept / "upstream-gate--reference-cache.json").write_text("{}")  # an old copy: it is dropped, not read
    for _ in range(2):
        runner._obtain_reference(tmp_path / "root", "a" * 40, ["tests/a.py"], False, ENV, venv, cache)
    assert len(calls) == 2 and not cache.exists() and list(kept.iterdir()) == []


def test_the_golden_stamps_are_kept_where_the_ci_says(monkeypatch, tmp_path):
    monkeypatch.setenv("GATE_REFERENCE_CACHE", str(tmp_path / "kept"))
    golden = _load("_gate_golden")
    assert golden.STAMPS == tmp_path / "kept" / "golden-checked"
    monkeypatch.delenv("GATE_REFERENCE_CACHE")
    assert _load("_gate_golden").STAMPS == ROOT / "target" / "gate" / "golden-checked"
