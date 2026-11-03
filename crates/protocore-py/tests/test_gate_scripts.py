# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The gate's own scripts: where they find the pinned checkout, and the
compiled extensions an older build leaves in ``python/``."""
from __future__ import annotations

import importlib.util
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
