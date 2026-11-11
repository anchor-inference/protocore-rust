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
        honest_problems=["the binding tests fail"], must_run=[], touched=set(), exceptions={},
        areas_of_module={}, tests=[], binding_failing=(wheel, release))
    out = capsys.readouterr().out
    block = out[out.index("== unit gate gate =="):]
    assert code == 1
    assert f"binding     wheel: {wheel[0]}" in block
    assert f"binding     release: {release[0]}" in block
    assert "binding     wheel: output in target/upstream-gate/binding-wheel.log" in block


def test_a_failure_after_touching_a_stand_in_is_a_stub_with_its_reason(tmp_path, monkeypatch, capsys):
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    runner = _load("export/scripts/run_upstream_tests.py")
    wheel = {
        "outcomes": {"t.py::touched_fail": "failed", "t.py::touched_error": "error", "t.py::plain_fail": "failed",
                     "t.py::touched_pass": "passed", "t.py::plain_error": "error"},
        "touched_stub": ["t.py::touched_fail", "t.py::touched_error", "t.py::touched_pass"],
        "stub_reasons": {"t.py::touched_fail": ["used protocore.x.Y"]},
    }
    changed = runner._count_failures_touching_stand_ins(wheel)
    assert changed == ["t.py::touched_error", "t.py::touched_fail"]
    assert wheel["outcomes"] == {
        "t.py::touched_fail": "stub", "t.py::touched_error": "stub", "t.py::plain_fail": "failed",
        "t.py::touched_pass": "passed", "t.py::plain_error": "error"}
    assert wheel["stub_reasons"]["t.py::touched_fail"] == ["failed after touching a stand-in", "used protocore.x.Y"]
    assert wheel["stub_reasons"]["t.py::touched_error"] == ["error after touching a stand-in"]
    assert runner._count_failures_touching_stand_ins(wheel) == []

    # What the unit gate says: the converted node is a stub of the area it was
    # blocked by, not a failure; one that never touched a stand-in still fails.
    monkeypatch.setattr(runner, "GATE_DIR", tmp_path / "target" / "upstream-gate")
    monkeypatch.setattr(runner, "REPO_ROOT", tmp_path)
    runner.GATE_DIR.mkdir(parents=True)
    result = dict(wheel["outcomes"])
    code = runner._unit_verdict(
        "gate", result=result, extra=[], reference={"outcomes": {n: "passed" for n in result}}, wheel=wheel,
        facts={}, honest_problems=[], must_run=[], touched=set(wheel["touched_stub"]), exceptions={},
        areas_of_module={}, tests=sorted(result))
    out = capsys.readouterr().out
    block = out[out.index("== unit gate gate =="):]
    assert code == 1
    assert "without touching a stand-in: t.py::touched" not in block
    assert "error without touching a stand-in: t.py::plain_error" in block
    assert "failed without touching a stand-in: t.py::plain_fail" in block
    assert "t.py::touched_fail  [stub]" in block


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
    assert klass("engine.context_manager.run_compaction") == ["host"]
    assert klass("engine.context_manager.has_proactive_work") == ["host"]  # an assignment is a patch too
    assert klass("engine.needs_compaction") == ["host"]
    assert klass("engine.llm") == ["port"]
    assert "engine.context_manager._compaction_llm" not in by_target  # data the binding does read back

    # The clock is a port for a test that only drives a turn; the test that
    # resumes reads the engine's own Clock and is a host patch.
    clock = {site.klass: site.nodes for site in by_target["time.monotonic"]}
    assert clock == {"port": ["tests/test_scanned.py::test_drives_a_turn_on_a_patched_clock"],
                     "host": ["tests/test_scanned.py::test_resumes_on_a_patched_clock"]}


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
