# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The gate's own scripts: where they find the pinned checkout, and the
compiled extensions an older build leaves in ``python/``."""
from __future__ import annotations

import importlib.util
import json
import os
import re
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]

#: A pinned-checkout path built by hand instead of through
#: ``export/scripts/_upstream.pinned_tree()``, which honours
#: ``PROTOCORE_PINNED_DIR``.
HAND_BUILT_PIN = re.compile(r"""["']export["']\s*/\s*["']pinned["']|["']export/pinned""")


def _load(relative: str):
    source = ROOT / relative
    spec = importlib.util.spec_from_file_location("_gate_" + source.stem, source)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    import _upstream  # noqa: PLC0415

    return _upstream.pinned_tree()


def test_no_gate_script_builds_the_pinned_path_itself():
    scripts = [*sorted((ROOT / "export").rglob("*.py")), *sorted((ROOT / "bench").rglob("*.py"))]
    offenders = [
        f"{path.relative_to(ROOT)}:{number}"
        for path in scripts
        if path.name != "_upstream.py" and "pinned" not in path.relative_to(ROOT).parts[:2]
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1)
        if HAND_BUILT_PIN.search(line)
    ]
    assert offenders == []


def test_protocore_pinned_dir_names_the_directory_of_pinned_checkouts(tmp_path):
    probe = "import _upstream; print(_upstream.PINNED_DIR)"
    env = {k: v for k, v in os.environ.items() if k != "PYTHONPATH"}
    env["PROTOCORE_PINNED_DIR"] = str(tmp_path)
    run = subprocess.run([sys.executable, "-c", probe], capture_output=True, text=True, env=env,
                         cwd=str(ROOT / "export" / "scripts"))
    assert run.returncode == 0, run.stderr
    assert run.stdout.strip() == str(tmp_path.resolve())


@pytest.mark.parametrize("generator", ["budgets.py", "text_tool_calls.py"])
def test_a_golden_generator_asks_the_gate_where_the_pin_is(monkeypatch, generator):
    # Without PROTOCORE_PINNED_TREE a generator takes the tree from
    # _upstream.pinned_tree(), which honours PROTOCORE_PINNED_DIR (above), and
    # does not build export/pinned/<sha> itself. A stand-in _upstream records
    # the call and hands out the gate's tree; nothing is checked out.
    tree = _pinned_tree()
    asked = []
    fake = type(sys)("_upstream")
    fake.pinned_tree = lambda rev=None: asked.append(rev) or tree
    monkeypatch.setitem(sys.modules, "_upstream", fake)
    monkeypatch.delenv("PROTOCORE_PINNED_TREE", raising=False)
    module = _load(f"export/gate/golden_cases/{generator}")
    assert asked, "the generator did not ask _upstream.pinned_tree() for the pin"
    assert module._pinned_tree() == tree


def _repo_with(tmp_path: Path, files: list[str]) -> Path:
    subprocess.run(["git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text("*.so\n*.pyd\n")
    for rel in files:
        path = tmp_path / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"\x7fELF")
    return tmp_path


def test_a_stale_extension_in_python_is_removed_and_named(tmp_path, capsys):
    clean = _load("export/scripts/clean_stale_extensions.py")
    repo = _repo_with(tmp_path, ["python/protocore/_native.abi3.so", "python/protocore/runtime/_old.pyd",
                                 "python/protocore/_rs.abi3.so", "python/protocore/__init__.py"])
    assert clean.main(["--root", str(repo)]) == 0
    out = capsys.readouterr().out
    assert "removed stale extension python/protocore/_native.abi3.so" in out
    assert "removed stale extension python/protocore/runtime/_old.pyd" in out
    assert not (repo / "python/protocore/_native.abi3.so").exists()
    assert not (repo / "python/protocore/runtime/_old.pyd").exists()
    # The package's own extension (a `maturin develop` copy) stays.
    assert (repo / "python/protocore/_rs.abi3.so").exists()
    assert (repo / "python/protocore/__init__.py").exists()


def test_check_mode_names_a_stale_extension_and_fails(tmp_path, capsys):
    clean = _load("export/scripts/clean_stale_extensions.py")
    repo = _repo_with(tmp_path, ["python/protocore/_native.abi3.so"])
    assert clean.main(["--root", str(repo), "--check"]) == 1
    assert "stale extension python/protocore/_native.abi3.so" in capsys.readouterr().out
    assert (repo / "python/protocore/_native.abi3.so").exists()
    assert clean.main(["--root", str(_repo_with(tmp_path / "clean", []))]) == 0


@pytest.mark.parametrize("script", ["scripts/gate.sh", "scripts/unit_gate.sh"])
def test_both_gates_clean_stale_extensions_before_anything_reads_python(script):
    text = (ROOT / script).read_text(encoding="utf-8")
    step = "\nrun stale_ext python3 export/scripts/clean_stale_extensions.py\n"
    assert step in text
    assert text.index(step) < text.index("\nrun fmt cargo fmt --all --check\n")


def test_the_unit_gate_block_names_the_failing_binding_tests(tmp_path, monkeypatch, capsys):
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    runner = _load("export/scripts/run_upstream_tests.py")
    monkeypatch.setattr(runner, "GATE_DIR", tmp_path / "target" / "upstream-gate")
    monkeypatch.setattr(runner, "REPO_ROOT", tmp_path)
    runner.GATE_DIR.mkdir(parents=True)
    wheel = ["FAILED test_rt_gil.py::test_a - AssertionError: assert 3 <= 2"]
    release = ["ERROR test_types_models.py::test_b - ImportError"]
    code = runner._unit_verdict(
        "gate", result={}, extra=[], reference={"outcomes": {}}, wheel={}, facts={},
        honest_problems=["the binding tests fail"], must_run=[], failure_class={}, exceptions={},
        areas_of_module={}, tests=[], binding_failing=(wheel, release))
    out = capsys.readouterr().out
    block = out[out.index("== unit gate gate =="):]
    assert code == 1
    assert f"binding     wheel: {wheel[0]}" in block
    assert f"binding     release: {release[0]}" in block
    assert "binding     wheel: output in target/upstream-gate/binding-wheel.log" in block


def _verdict_block(runner, tmp_path, monkeypatch, capsys, wheel, exceptions=None):
    """Judge ``wheel`` and print what the unit gate says of it; return (classes, exit code, block)."""
    classes = runner._judge_failures(wheel, exceptions or {})
    monkeypatch.setattr(runner, "GATE_DIR", tmp_path / "target" / "upstream-gate")
    monkeypatch.setattr(runner, "REPO_ROOT", tmp_path)
    runner.GATE_DIR.mkdir(parents=True, exist_ok=True)
    result = dict(wheel["outcomes"])
    failure_class = {**{n: "excepted" for n in classes["excepted"]}, **{n: "open" for n in classes["open"]}}
    code = runner._unit_verdict(
        "gate", result=result, extra=[], reference={"outcomes": {n: "passed" for n in result}}, wheel=wheel,
        facts={}, honest_problems=[], must_run=[], failure_class=failure_class, exceptions=exceptions or {},
        areas_of_module={}, tests=sorted(result))
    out = capsys.readouterr().out
    return classes, code, out[out.index("== unit gate gate =="):]


def test_a_failure_is_excused_only_by_what_it_says(tmp_path, monkeypatch, capsys):
    """A failed or errored node is ``stub`` when its failure names a stand-in, ``excepted`` when it
    holds its exception's ``expect``, and ``open`` otherwise - touching a stand-in is not a reason."""
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    runner = _load("export/scripts/run_upstream_tests.py")
    exceptions = {
        "t.py::patched": ("area", "reason", "substitute", "assert 1 == 2"),
        "t.py::patched_other": ("area", "reason", "substitute", "assert 1 == 2"),
    }
    wheel = {
        "outcomes": {"t.py::unbuilt_fail": "failed", "t.py::unbuilt_error": "error", "t.py::touched_other": "failed",
                     "t.py::plain_fail": "failed", "t.py::touched_pass": "passed", "t.py::plain_error": "error",
                     "t.py::patched": "failed", "t.py::patched_other": "failed"},
        "touched_stub": ["t.py::unbuilt_fail", "t.py::unbuilt_error", "t.py::touched_other", "t.py::touched_pass",
                         "t.py::patched_other"],
        "stub_reasons": {"t.py::unbuilt_fail": ["used protocore.x.Y"]},
        "failure_text": {
            "t.py::unbuilt_fail": "protocore._rs.UnbuiltError: protocore.x.Y is not built yet",
            "t.py::unbuilt_error": "RuntimeError: a task died\nprotocore.x.Y is not built yet",
            "t.py::touched_other": "assert 3 == 4",
            "t.py::plain_fail": "assert 3 == 4",
            "t.py::plain_error": "KeyError: 'x'",
            "t.py::patched": "assert 1 == 2",
            "t.py::patched_other": "TimeoutError",
        },
    }
    classes = runner._judge_failures(wheel, exceptions)
    assert classes == {"stub": ["t.py::unbuilt_error", "t.py::unbuilt_fail"], "excepted": ["t.py::patched"],
                       "open": ["t.py::patched_other", "t.py::plain_error", "t.py::plain_fail",
                                "t.py::touched_other"]}
    assert wheel["outcomes"]["t.py::unbuilt_fail"] == "stub"
    assert wheel["outcomes"]["t.py::patched"] == "failed"  # excused, still failed
    assert wheel["stub_reasons"]["t.py::unbuilt_fail"] == ["failed after touching a stand-in", "used protocore.x.Y"]
    assert wheel["stub_reasons"]["t.py::unbuilt_error"] == ["error after touching a stand-in"]
    assert "does not name one" in wheel["failure_reasons"]["t.py::touched_other"]
    assert "not with the exception's expect" in wheel["failure_reasons"]["t.py::patched_other"]
    assert "no exception, no stand-in" in wheel["failure_reasons"]["t.py::plain_fail"]
    assert runner._judge_failures(wheel, exceptions)["stub"] == []

    # The split the gate prints: failed and error cells carry excepted and open.
    result = dict(wheel["outcomes"])
    split = runner._split_counts(result, {n: k for k in ("excepted", "open") for n in classes[k]})
    cells = runner._cells(split)
    assert "failed=4(excepted=1 open=3)" in cells
    assert "error=1(excepted=0 open=1)" in cells
    assert "passed=1" in cells and "stub=2" in cells


def test_the_unit_gate_fails_a_node_no_exception_excuses(tmp_path, monkeypatch, capsys):
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    runner = _load("export/scripts/run_upstream_tests.py")
    exceptions = {"t.py::patched": ("area", "reason", "substitute", "assert 1 == 2")}
    wheel = {
        "outcomes": {"t.py::unbuilt": "failed", "t.py::patched": "failed", "t.py::touched_other": "failed",
                     "t.py::plain_error": "error"},
        "touched_stub": ["t.py::unbuilt", "t.py::touched_other"],
        "stub_reasons": {},
        "failure_text": {"t.py::unbuilt": "protocore._rs.UnbuiltError: protocore.x.Y is not built yet",
                         "t.py::patched": "assert 1 == 2", "t.py::touched_other": "assert 3 == 4",
                         "t.py::plain_error": "KeyError"},
    }
    classes, code, block = _verdict_block(runner, tmp_path, monkeypatch, capsys, wheel, exceptions)
    assert code == 1
    assert "outcomes    " in block and "failed=2(excepted=1 open=1)" in block and "error=1(excepted=0 open=1)" in block
    assert "t.py::unbuilt  [stub]" in block
    assert "no exception that matches it: t.py::touched_other" in block
    assert "no exception that matches it: t.py::plain_error" in block
    assert "no exception that matches it: t.py::patched" not in block
    details = json.loads((runner.GATE_DIR / "unit-gate.json").read_text(encoding="utf-8"))
    assert details["failed_excepted"] == ["t.py::patched"]
    assert details["failed_open"] == ["t.py::plain_error", "t.py::touched_other"]


def test_the_failure_text_of_a_node_reaches_the_summary(tmp_path):
    """The plugin keeps what a failed node said (every exception of its chain and the ``E`` lines of
    its traceback), so the runner can look for an exception's ``expect`` in it."""
    (tmp_path / "test_says.py").write_text(
        "def test_assert():\n    left = 1\n    assert left == 2, 'the expected message'\n\n"
        "def test_chain():\n    try:\n        raise KeyError('inner')\n"
        "    except KeyError as error:\n        raise RuntimeError('outer') from error\n\n"
        "def test_ok():\n    print('captured but not a failure')\n", encoding="utf-8")
    summary = tmp_path / "summary.json"
    spec = tmp_path / "spec.json"
    spec.write_text(json.dumps({"mode": "reference", "summary": str(summary)}), encoding="utf-8")
    env = {**os.environ, "PROTOCORE_GATE_SPEC": str(spec), "PYTHONPATH": str(ROOT / "export" / "scripts"),
           "PYTHONDONTWRITEBYTECODE": "1"}
    subprocess.run([sys.executable, "-m", "pytest", "-q", "-p", "_gate_plugin", "-p", "no:cacheprovider",
                    "test_says.py"], cwd=tmp_path, env=env, capture_output=True, text=True, timeout=120)
    texts = json.loads(summary.read_text(encoding="utf-8"))["failure_text"]
    assert sorted(texts) == ["test_says.py::test_assert", "test_says.py::test_chain"]
    assert "the expected message" in texts["test_says.py::test_assert"]
    assert "assert 1 == 2" in texts["test_says.py::test_assert"]
    assert "KeyError" in texts["test_says.py::test_chain"] and "RuntimeError: outer" in texts["test_says.py::test_chain"]


def test_an_exception_without_expect_is_refused(tmp_path, monkeypatch, capsys):
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    monkeypatch.setattr(sys, "dont_write_bytecode", True)
    import _subsets  # noqa: PLC0415

    for kind in ("subsets.d", "native_exceptions.d", "log_messages.d"):
        (tmp_path / kind).mkdir()
    (tmp_path / "subsets.d" / "demo.toml").write_text('area = "demo"\nfiles = ["tests/test_a.py"]\n', encoding="utf-8")
    entry = ('area = "demo"\n[[exceptions]]\ntests = ["tests/test_a.py::test_x"]\nreason = "r"\n'
             'native_substitute = "s"\n')
    (tmp_path / "native_exceptions.d" / "demo.toml").write_text(entry, encoding="utf-8")
    monkeypatch.setattr(_subsets, "GATE", tmp_path)
    upstream = tmp_path / "up"
    (upstream / "tests").mkdir(parents=True)
    (upstream / "tests" / "test_a.py").write_text("", encoding="utf-8")
    with pytest.raises(SystemExit) as refused:
        _subsets.load(upstream)
    assert "do not merge" in str(refused.value)
    assert "needs expect" in capsys.readouterr().err
    (tmp_path / "native_exceptions.d" / "demo.toml").write_text(entry + 'expect = "assert x"\n', encoding="utf-8")
    assert _subsets.load(upstream).exceptions["tests/test_a.py::test_x"] == ("demo", "r", "s", "assert x")


def _either_gate(tmp_path, monkeypatch, extra):
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    monkeypatch.setattr(sys, "dont_write_bytecode", True)
    import _subsets  # noqa: PLC0415

    for kind in ("subsets.d", "native_exceptions.d", "log_messages.d"):
        (tmp_path / kind).mkdir()
    (tmp_path / "subsets.d" / "demo.toml").write_text('area = "demo"\nfiles = ["tests/test_a.py"]\n', encoding="utf-8")
    entry = ('area = "demo"\n[[exceptions]]\ntests = ["tests/test_a.py::test_x"]\nreason = "r"\n'
             'native_substitute = "s"\nexpect = "assert x"\n' + extra)
    (tmp_path / "native_exceptions.d" / "demo.toml").write_text(entry, encoding="utf-8")
    monkeypatch.setattr(_subsets, "GATE", tmp_path)
    upstream = tmp_path / "up"
    (upstream / "tests").mkdir(parents=True)
    (upstream / "tests" / "test_a.py").write_text("", encoding="utf-8")
    return _subsets, upstream


def test_an_exception_of_outcome_either_names_the_silent_difference_it_is_written_for(tmp_path, monkeypatch, capsys):
    subsets, upstream = _either_gate(tmp_path, monkeypatch, 'outcome = "either"\nsilent_difference = 15\n')
    loaded = subsets.load(upstream)
    assert loaded.either == {"tests/test_a.py::test_x": 15}
    # The entry is a native exception as any other: the tuple is the same.
    assert loaded.exceptions["tests/test_a.py::test_x"] == ("demo", "r", "s", "assert x")


@pytest.mark.parametrize(
    ("extra", "message"),
    [
        ('outcome = "either"\n', "needs silent_difference"),
        ('outcome = "either"\nsilent_difference = 0\n', "needs silent_difference"),
        ('outcome = "either"\nsilent_difference = "15"\n', "needs silent_difference"),
        ('outcome = "either"\nsilent_difference = true\n', "needs silent_difference"),
        ('outcome = "sometimes"\nsilent_difference = 15\n', "the only value is 'either'"),
        ('outcome = ""\nsilent_difference = 15\n', "the only value is 'either'"),
        ('silent_difference = 15\n', "silent_difference without outcome"),
    ],
)
def test_an_exception_of_outcome_either_without_its_silent_difference_or_with_another_value_is_refused(
        tmp_path, monkeypatch, capsys, extra, message):
    subsets, upstream = _either_gate(tmp_path, monkeypatch, extra)
    with pytest.raises(SystemExit) as refused:
        subsets.load(upstream)
    assert "do not merge" in str(refused.value)
    assert message in capsys.readouterr().err


def test_an_exception_without_outcome_is_not_either(tmp_path, monkeypatch):
    subsets, upstream = _either_gate(tmp_path, monkeypatch, "")
    assert subsets.load(upstream).either == {}


SCANNED_TESTS = '''
import time

import pytest


def test_patches_a_method_of_the_context_manager(engine, monkeypatch):
    monkeypatch.setattr(engine.context_manager, "run_compaction", lambda *a: None)
    engine.context_manager.has_proactive_work = lambda *a: False


def test_patches_the_compaction_seam(engine, monkeypatch):
    monkeypatch.setattr(engine, "needs_compaction", lambda: True)


def test_patches_a_port_and_a_data_attribute(engine, monkeypatch):
    monkeypatch.setattr(engine, "llm", object())
    engine.context_manager._compaction_llm = object()


def _frozen(monkeypatch):
    monkeypatch.setattr(time, "monotonic", lambda: 50.0)


async def test_drives_a_turn_on_a_patched_clock(engine, monkeypatch):
    _frozen(monkeypatch)
    await engine.run()


async def test_resumes_on_a_patched_clock(engine, monkeypatch):
    _frozen(monkeypatch)
    await engine.resume_from_snapshot({})
'''


def test_the_scanner_does_not_count_unseen_instance_patches_as_honoured(tmp_path, monkeypatch):
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    monkeypatch.setattr(sys, "dont_write_bytecode", True)
    import scan_monkeypatch as scanner  # noqa: PLC0415

    manager = tmp_path / "protocore" / "runtime" / "context" / "manager.py"
    manager.parent.mkdir(parents=True)
    manager.write_text("class ContextManager:\n    def run_compaction(self): ...\n"
                       "    def has_proactive_work(self): ...\n    def _unused(self): ...\n", encoding="utf-8")
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests" / "test_scanned.py").write_text(SCANNED_TESTS, encoding="utf-8")
    sites = scanner.scan(tmp_path)
    by_target = {}
    for site in sites:
        by_target.setdefault(site.target, []).append(site)
    klass = lambda target: sorted({site.klass for site in by_target[target]})  # noqa: E731
    # The turn calls the compaction methods of an engine's manager through the host when they are
    # replaced (HOSTED_METHODS, host_pass.rs): reached, an assignment as much as a monkeypatch.
    assert klass("engine.context_manager.run_compaction") == ["port"]
    # A plain assignment is recorded only when the binding does not honour it.
    assert "engine.context_manager.has_proactive_work" not in by_target
    # The engine's compaction gates set on the instance are called by the turn (call_attr_truthy).
    assert klass("engine.needs_compaction") == ["port"]
    assert klass("engine.llm") == ["port"]
    assert "engine.context_manager._compaction_llm" not in by_target  # data the binding does read back

    # The clock is a port for a test that drives a turn, and for one that
    # resumes while the resume reads the host's clock; without the switch in
    # the binding the resuming test is a host patch.
    clock = {site.klass: site.nodes for site in by_target["time.monotonic"]}
    assert clock == {"port": ["tests/test_scanned.py::test_drives_a_turn_on_a_patched_clock",
                              "tests/test_scanned.py::test_resumes_on_a_patched_clock"]}
    monkeypatch.setattr(scanner, "_resume_reads_host_clock", lambda claim=None: False)
    by_target = {}
    for site in scanner.scan(tmp_path):
        by_target.setdefault(site.target, []).append(site)
    clock = {site.klass: site.nodes for site in by_target["time.monotonic"]}
    assert clock == {"port": ["tests/test_scanned.py::test_drives_a_turn_on_a_patched_clock"],
                     "host": ["tests/test_scanned.py::test_resumes_on_a_patched_clock"]}

    # The scan believes the refusal only while the binding's source holds it: with the flag, the
    # __setattr__ or the UnbuiltError gone, or a method the native class does not have, it is open again.
    names = scanner._native_manager_methods()
    assert "needs_compaction" in names
    assert not {"run_compaction", "has_proactive_work", "force_compaction", "build_context"} & names
    source = tmp_path / "manager.rs"
    for text in ("", "fn run_compaction() {}", "engine_held fn __setattr__ UnbuiltError"):
        source.write_text(text, encoding="utf-8")
        monkeypatch.setattr(scanner, "REFUSAL_SOURCE", source)
        assert scanner._native_manager_methods() is None
    source.write_text("engine_held UnbuiltError #[pymethods] impl X { fn __setattr__() {} fn run_compaction() {} }",
                      encoding="utf-8")
    refused = scanner._native_manager_methods()
    assert "run_compaction" in refused and "has_proactive_work" not in refused
    sites = scanner.scan(tmp_path)
    assert {s.target: s.klass for s in sites}["engine.context_manager.run_compaction"] == "refused"
    assert {s.target: s.klass for s in sites}["engine.context_manager.has_proactive_work"] == "host"
    monkeypatch.setattr(scanner, "REFUSAL_SOURCE", tmp_path / "missing.rs")
    assert {s.target: s.klass for s in scanner.scan(tmp_path)}["engine.context_manager.run_compaction"] == "host"


#: A test file whose nodes never end: a busy loop in a coroutine, one in plain
#: code that swallows ``Exception``, and a node after them that must still run.
ENDLESS_NODES = '''
import asyncio


async def test_an_endless_coroutine():
    while True:
        await asyncio.sleep(0)


def test_an_endless_loop_that_swallows_exceptions():
    while True:
        try:
            sum(range(100))
        except Exception:
            pass


def test_the_node_after_them_runs():
    assert True
'''


def test_a_node_that_does_not_end_fails_and_the_session_goes_on(tmp_path):
    (tmp_path / "test_endless.py").write_text(ENDLESS_NODES, encoding="utf-8")
    summary = tmp_path / "summary.json"
    spec = tmp_path / "spec.json"
    spec.write_text(json.dumps({"mode": "reference", "summary": str(summary), "node_timeout": 0.5,
                                "node_timeout_repeat": 0.2, "node_timeout_grace": 30.0}), encoding="utf-8")
    env = {**os.environ, "PROTOCORE_GATE_SPEC": str(spec), "PYTHONPATH": str(ROOT / "export" / "scripts"),
           "PYTHONDONTWRITEBYTECODE": "1"}
    proc = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "_gate_plugin", "-p", "no:cacheprovider",
         "-o", "asyncio_mode=auto", "test_endless.py"],
        cwd=tmp_path, env=env, capture_output=True, text=True, timeout=120)
    data = json.loads(summary.read_text(encoding="utf-8"))
    assert data["outcomes"] == {
        "test_endless.py::test_an_endless_coroutine": "failed",
        "test_endless.py::test_an_endless_loop_that_swallows_exceptions": "failed",
        "test_endless.py::test_the_node_after_them_runs": "passed",
    }, proc.stdout
    assert sorted(data["timed_out"]) == [
        "test_endless.py::test_an_endless_coroutine",
        "test_endless.py::test_an_endless_loop_that_swallows_exceptions",
    ]
    assert "GateNodeTimeout" in proc.stdout


#: Where the node's timeout is delivered in each run of ``test_a_timeout_in_any_part_of_a_node_fails_the_node_and_the_session_goes_on``:
#: ``(the node's outcome, whether the summary lists it as timed out)``. The signal is sent by the run itself, at that very point,
#: and the timer is set far past the run: nothing waits for a clock, so a loaded host cannot move the signal into another part.
#: In a phase (setup, call, teardown) the exception is the node's failure; between the phases and while pytest writes about
#: them it would end the session, so the node is failed by its report instead; after its teardown it has nothing left to fail.
TIMEOUT_AT = {
    "setup": ("error", True),
    "call": ("failed", True),
    "teardown": ("error", True),
    "report of the setup": ("failed", True),
    "report of the call": ("failed", True),
    "line of the start": ("failed", True),
    "line of the call": ("failed", True),
    "report of the teardown": ("passed", False),
    "line of the teardown": ("passed", False),
    "end of the node": ("passed", False),
}

TIMEOUT_NODES = '''
import pytest


@pytest.fixture
def fixture():
    __import__("conftest").send("setup")
    yield
    __import__("conftest").send("teardown")


def test_the_node(fixture):
    __import__("conftest").send("call")


def test_the_node_after_it_runs():
    assert True
'''

TIMEOUT_CONFTEST = '''
import os
import signal

import pytest

AT = os.environ["TIMEOUT_AT"]
SENT = []


def send(where):
    """The timeout of the node, delivered here: the handler runs before ``raise_signal`` returns."""
    if where == AT and not SENT:
        SENT.append(where)
        signal.raise_signal(signal.SIGALRM)


def _the_node(item):
    return item.name == "test_the_node"


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    outcome = yield
    if _the_node(item) and AT == f"report of the {call.when}":
        send(AT)


# Before the plugin's ``logstart`` arms the timer there is nothing to deliver: after it.
@pytest.hookimpl(trylast=True)
def pytest_runtest_logstart(nodeid, location):
    if nodeid.endswith("::test_the_node"):
        send("line of the start")


def pytest_runtest_logreport(report):
    if report.nodeid.endswith("::test_the_node") and AT == f"line of the {report.when}":
        send(AT)


# Before the plugin's ``logfinish`` takes the timer down.
@pytest.hookimpl(tryfirst=True)
def pytest_runtest_logfinish(nodeid, location):
    if nodeid.endswith("::test_the_node"):
        send("end of the node")
'''


@pytest.mark.parametrize("where", sorted(TIMEOUT_AT))
def test_a_timeout_in_any_part_of_a_node_fails_the_node_and_the_session_goes_on(tmp_path, where):
    """The node's timeout arrives in the part of the run that ``where`` names, and the session ends the node by it (or
    leaves it alone, when it is over), and runs the next node. Raised where pytest is not running the node's code (the
    report of a phase, a line written to the terminal), the same exception ended the session with an ``INTERNALERROR``."""
    (tmp_path / "test_timeout.py").write_text(TIMEOUT_NODES, encoding="utf-8")
    (tmp_path / "conftest.py").write_text(TIMEOUT_CONFTEST, encoding="utf-8")
    summary = tmp_path / "summary.json"
    spec = tmp_path / "spec.json"
    spec.write_text(json.dumps({"mode": "reference", "summary": str(summary), "node_timeout": 600.0}), encoding="utf-8")
    env = {**os.environ, "PROTOCORE_GATE_SPEC": str(spec), "PYTHONPATH": f"{ROOT / 'export' / 'scripts'}{os.pathsep}{tmp_path}",
           "PYTHONDONTWRITEBYTECODE": "1", "TIMEOUT_AT": where}
    proc = subprocess.run([sys.executable, "-m", "pytest", "-q", "-p", "_gate_plugin", "-p", "no:cacheprovider", "test_timeout.py"],
                          cwd=tmp_path, env=env, capture_output=True, text=True, timeout=120)
    assert "INTERNALERROR>" not in proc.stdout + proc.stderr, proc.stdout[-3000:]
    data = json.loads(summary.read_text(encoding="utf-8"))
    outcome, listed = TIMEOUT_AT[where]
    assert data["outcomes"] == {"test_timeout.py::test_the_node": outcome,
                                "test_timeout.py::test_the_node_after_it_runs": "passed"}, proc.stdout
    assert list(data["timed_out"]) == (["test_timeout.py::test_the_node"] if listed else [])


def test_the_plugin_leaves_nothing_behind_when_the_interpreter_exits(tmp_path):
    """The audit hook and the turn trace read the plugin's globals, which the
    interpreter clears before its last audit events: a run must end without
    ``Exception ignored in audit hook`` on stderr."""
    (tmp_path / "test_plain.py").write_text("def test_plain():\n    assert True\n", encoding="utf-8")
    spec = tmp_path / "spec.json"
    spec.write_text(json.dumps({"mode": "reference", "summary": str(tmp_path / "summary.json")}), encoding="utf-8")
    env = {**os.environ, "PROTOCORE_GATE_SPEC": str(spec), "PYTHONPATH": str(ROOT / "export" / "scripts"),
           "PYTHONDONTWRITEBYTECODE": "1"}
    proc = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", "-p", "_gate_plugin", "-p", "no:cacheprovider", "test_plain.py"],
        cwd=tmp_path, env=env, capture_output=True, text=True, timeout=120)
    assert proc.returncode == 0, proc.stdout
    assert "Exception ignored" not in proc.stderr + proc.stdout, proc.stderr


def test_the_gate_summary_line_carries_the_failed_split(tmp_path):
    """``scripts/gate.sh`` reads the runner's ``failed N = excepted X + open Y`` into its "upstream tests" line."""
    text = (ROOT / "scripts" / "gate.sh").read_text(encoding="utf-8")
    start = text.index("failed_split=$(")
    snippet = text[start:text.index("\n", start)]
    log = tmp_path / "upstream.log"
    log.write_text("noise\nfailed      38 = excepted 13 + open 25  (excepted: a native exception's expect)\n"
                   "outcomes    x\n", encoding="utf-8")
    out = subprocess.run(["bash", "-c", f'LOG_DIR={tmp_path}; cp {log} $LOG_DIR/upstream.log; {snippet}; '
                          'echo "[$failed_split]"'], capture_output=True, text=True, check=True).stdout
    assert out.strip() == "[failed 38 (excepted 13, open 25)]"
    log.write_text("no split here\n", encoding="utf-8")
    out = subprocess.run(["bash", "-c", f'LOG_DIR={tmp_path}; {snippet}; echo "[${{failed_split:+; $failed_split}}]"'],
                         capture_output=True, text=True, check=True).stdout
    assert out.strip() == "[]"
    assert 'note "upstream tests" "RED, accepted (source_shape and excepted failures only${failed_split:+; $failed_split})"' in text


def _smoke_checkout(tmp_path: Path) -> Path:
    """What the smoke job has: a fresh checkout of the files the x86_64 smoke reads, and no ``target/``."""
    checkout = tmp_path / "checkout"
    for relative in ("scripts/gate_wheel_smoke.sh", "scripts/gate_pins.sh",
                     "export/scripts/gate_wheel_smoke.py", "export/scripts/gate_manifest.py"):
        (checkout / relative).parent.mkdir(parents=True, exist_ok=True)
        (checkout / relative).write_bytes((ROOT / relative).read_bytes())
    (checkout / "scripts" / "gate_wheel_smoke.sh").chmod(0o755)
    return checkout


@pytest.mark.parametrize("runner_temp", [True, False], ids=["runner-temp", "no-runner-temp"])
def test_the_x86_64_smoke_runs_in_a_checkout_without_target(tmp_path, runner_temp):
    """The smoke job downloads the build and runs no cargo, so its checkout has no ``target/``: the scripts the
    container reads are staged under RUNNER_TEMP (``target/ci-job`` off CI), and removed after the run."""
    checkout = _smoke_checkout(tmp_path)
    dist = tmp_path / "dist"
    (dist / "release").mkdir(parents=True)
    (dist / "release" / "protocore_rust-0-cp312-abi3-manylinux_2_28_x86_64.whl").write_bytes(b"")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    seen = tmp_path / "docker-run"
    # A docker that answers `image inspect` and, for `run`, records what its /io mount held.
    (bin_dir / "docker").write_text(
        "#!/usr/bin/env bash\n"
        "[ \"$1\" = run ] || exit 0\n"
        "while [ $# -gt 0 ]; do\n"
        "    case \"$1\" in -v) case \"$2\" in *:/io:ro) ls \"${2%:/io:ro}\" > \"$SMOKE_SEEN\" ;; esac; shift ;; esac\n"
        "    shift\n"
        "done\n", encoding="utf-8")
    (bin_dir / "docker").chmod(0o755)
    env = {"PATH": f"{bin_dir}:/usr/bin:/bin", "HOME": str(tmp_path), "GITHUB_SHA": "0" * 40, "SMOKE_SEEN": str(seen)}
    scratch = tmp_path / "runner-temp" if runner_temp else checkout / "target" / "ci-job"
    if runner_temp:
        scratch.mkdir()
        env["RUNNER_TEMP"] = str(scratch)
    proc = subprocess.run([str(checkout / "scripts" / "gate_wheel_smoke.sh"), "x86_64", "cp312", str(dist)],
                          capture_output=True, text=True, env=env)
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert seen.read_text(encoding="utf-8").split() == ["gate_manifest.py", "gate_wheel_smoke.py"]
    assert scratch.is_dir() and list(scratch.iterdir()) == []
    if runner_temp:
        assert not (checkout / "target").exists()


def test_the_debug_gate_block_names_the_failing_binding_tests(tmp_path):
    """``scripts/gate_debug.sh`` prints a part of the runner's block into the job's log: the lines that name a
    failing binding test and the must-run nodes are in that part."""
    text = (ROOT / "scripts" / "gate_debug.sh").read_text(encoding="utf-8")
    start = text.index("sed -n '/^== upstream gate ==$/")
    snippet = text[start:text.index("\n", start)]
    log = tmp_path / "debug.log"
    log.write_text("binding     release: FAILED before the block\n== upstream gate ==\n"
                   "release     x.whl (no features) checks=FAIL binding_tests: 1 failed must_run=0/0\n"
                   "binding     release: FAILED tests/test_a.py::test_b - assert 0 >= 1\n"
                   "binding     release: output in target/upstream-gate/binding-release.log\n"
                   "must_run    1/2 passed (tests/x.py)\n"
                   "areas\n  total             nodes=1\n"
                   "FAIL        1 check of the release wheel failed: the binding tests fail\n", encoding="utf-8")
    out = subprocess.run(["bash", "-c", snippet.replace('"$log"', f'"{log}"')],
                         capture_output=True, text=True, check=True).stdout.splitlines()
    assert out == ["release     x.whl (no features) checks=FAIL binding_tests: 1 failed must_run=0/0",
                   "binding     release: FAILED tests/test_a.py::test_b - assert 0 >= 1",
                   "binding     release: output in target/upstream-gate/binding-release.log",
                   "must_run    1/2 passed (tests/x.py)",
                   "FAIL        1 check of the release wheel failed: the binding tests fail"]


def test_one_failing_binding_test_of_the_release_wheel_is_one_named_check(tmp_path, monkeypatch):
    """A release wheel whose binding tests fail by one node has one failed check, and the verdict names the
    check and the node - not "2 checks" with neither named."""
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    runner = _load("export/scripts/run_upstream_tests.py")
    monkeypatch.setattr(runner, "GATE_DIR", tmp_path / "gate")
    wheel_file = tmp_path / "protocore_rust-0-cp312-abi3-manylinux_2_28_x86_64.whl"
    import zipfile  # noqa: PLC0415

    with zipfile.ZipFile(wheel_file, "w") as archive:
        archive.writestr("protocore/_rs.abi3.so", b"\x7fELF release")
    node = "FAILED ../../crates/protocore-py/tests/test_gate_bench.py::test_x - assert (5 - 5) >= 60"
    monkeypatch.setattr(runner, "_make_venv", lambda venv, python, extra: tmp_path / "venv" / "bin" / "python")
    monkeypatch.setattr(runner, "_site_packages", lambda py, env: tmp_path / "site")
    monkeypatch.setattr(runner, "_check_wheel", lambda py, env, wheel, site: {"problems": []})
    probe = json.dumps({"counters": runner.RELEASE_COUNTERS, "aids": []})
    monkeypatch.setattr(runner.subprocess, "run",
                        lambda cmd, **kw: subprocess.CompletedProcess(cmd, 0, probe + "\n", ""))
    monkeypatch.setattr(runner, "_binding_tests", lambda *a, **kw: subprocess.CompletedProcess(
        [], 1, f"{node}\n1 failed, 2817 passed in 139.13s\n", ""))
    release = runner._release_wheel(sys.executable, tmp_path, "", [], wheel_file)
    assert release["problems"] == ["the binding tests fail: 1 failed, 2817 passed in 139.13s"]
    assert release["binding_failing"] == [node]
    assert runner._release_summary(release) == (
        "1 check of the release wheel failed: the binding tests fail: 1 failed, 2817 passed in 139.13s "
        "(FAILED ../../crates/protocore-py/tests/test_gate_bench.py::test_x)")
    two = {"problems": ["the extension carries _TestTurn", "the test aid _TestTurn is importable"]}
    assert runner._release_summary(two) == ("2 checks of the release wheel failed: the extension carries _TestTurn; "
                                            "the test aid _TestTurn is importable")
