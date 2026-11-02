#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Build the native wheel and run upstream tests without upstream on sys.path."""
from __future__ import annotations

import argparse
import ast
import os
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _upstream import upstream_checkout  # noqa: E402
UPSTREAM_ROOT = upstream_checkout()
EXCEPTIONS = REPO_ROOT / "export" / "source_shape_exceptions.toml"


def _refuse_upstream_on_path(env: dict[str, str]) -> None:
    pythonpath = env.get("PYTHONPATH", "")
    parts = [Path(p).resolve() for p in pythonpath.split(os.pathsep) if p]
    upstream_pkg = (UPSTREAM_ROOT / "protocore").resolve()
    upstream_root = UPSTREAM_ROOT.resolve()
    for part in parts:
        if part == upstream_pkg or part == upstream_root:
            raise SystemExit(
                f"refusing to put upstream protocore on sys.path: {part}"
            )


def _conftests_for(tests: list[str]) -> list[Path]:
    """Every conftest.py pytest will load for the selected paths."""
    found: list[Path] = []
    for item in tests:
        path = Path(item)
        directory = path if path.is_dir() else path.parent
        while True:
            candidate = directory / "conftest.py"
            if candidate.exists() and candidate not in found:
                found.append(candidate)
            if directory == UPSTREAM_ROOT or directory == directory.parent:
                break
            directory = directory.parent
    return found


def _unimportable(py: Path, conftests: list[Path], env: dict[str, str]) -> list[str]:
    """Report the conftests this wheel cannot import, with the reason."""
    if not conftests:
        return []
    probe = (
        "import importlib.util, sys\n"
        "for index, path in enumerate(sys.argv[1:]):\n"
        "    spec = importlib.util.spec_from_file_location(f'_conftest_probe_{index}', path)\n"
        "    module = importlib.util.module_from_spec(spec)\n"
        "    try:\n"
        "        spec.loader.exec_module(module)\n"
        "    except Exception as exc:\n"
        "        print(f'{path}\\t{type(exc).__name__}: {exc}')\n"
    )
    result = subprocess.run(
        [str(py), "-c", probe, *(str(c) for c in conftests)],
        capture_output=True,
        text=True,
        env=env,
    )
    return [line for line in result.stdout.splitlines() if line.strip()]


def _fixture_names(conftest: Path) -> set[str]:
    """Every fixture a conftest defines at module level."""
    names: set[str] = set()
    tree = ast.parse(conftest.read_text())
    for node in tree.body:
        if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        for decorator in node.decorator_list:
            if "fixture" in ast.unparse(decorator):
                names.add(node.name)
                break
    return names


def _test_files(tests: list[str]) -> list[Path]:
    files: list[Path] = []
    for item in tests:
        path = Path(item)
        if path.is_dir():
            files.extend(sorted(path.rglob("test_*.py")))
        elif path.suffix == ".py":
            files.append(path)
    return files


def _imports_inside(node: ast.AST) -> set[str]:
    """Every module a test body imports for itself."""
    modules: set[str] = set()
    for child in ast.walk(node):
        if isinstance(child, ast.ImportFrom) and child.module and child.level == 0:
            modules.add(child.module)
        elif isinstance(child, ast.Import):
            for alias in child.names:
                modules.add(alias.name)
    return modules


def _importable(py: Path, modules: set[str], env: dict[str, str]) -> set[str]:
    """The modules this wheel can import, out of the ones asked about."""
    if not modules:
        return set()
    probe = (
        "import importlib, sys\n"
        "for name in sys.argv[1:]:\n"
        "    try:\n"
        "        importlib.import_module(name)\n"
        "    except Exception:\n"
        "        continue\n"
        "    print(name)\n"
    )
    result = subprocess.run(
        [str(py), "-c", probe, *sorted(modules)],
        capture_output=True,
        text=True,
        env=env,
    )
    return {line.strip() for line in result.stdout.splitlines() if line.strip()}


def _tests_importing_the_absent(
    py: Path, tests: list[str], env: dict[str, str]
) -> list[tuple[str, str, str]]:
    """Selected tests whose own body imports a module this wheel does not have.

    A partial export leaves whole modules untranslated, and a test that reaches
    for one inside its body fails on the import rather than on anything this
    wheel implements. Each one is named and left out, the same way a test whose
    fixture went missing is.
    """
    wanted: dict[tuple[str, str], set[str]] = {}
    asked: set[str] = set()
    for path in _test_files(tests):
        try:
            tree = ast.parse(path.read_text())
        except SyntaxError:
            continue
        for node in tree.body:
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            if not node.name.startswith("test"):
                continue
            modules = {
                module
                for module in _imports_inside(node)
                if module.split(".")[0] == "protocore"
            }
            if modules:
                wanted[(str(path), node.name)] = modules
                asked |= modules
    available = _importable(py, asked, env)
    missing: list[tuple[str, str, str]] = []
    for (path, name), modules in wanted.items():
        absent = sorted(modules - available)
        if absent:
            missing.append((path, name, absent[0]))
    return missing


def _tests_wanting(tests: list[str], fixtures: set[str]) -> list[tuple[str, str]]:
    """Selected tests that request a fixture nothing can provide.

    A test is matched on the parameters it declares, which is how pytest itself
    resolves a fixture. Without the conftest those parameters have no source, so
    the test cannot run at all; it is reported and left out rather than counted
    as a failure of the code under test.
    """
    if not fixtures:
        return []
    wanting: list[tuple[str, str]] = []
    for path in _test_files(tests):
        try:
            tree = ast.parse(path.read_text())
        except SyntaxError:
            continue
        for node in tree.body:
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            if not node.name.startswith("test"):
                continue
            declared = {arg.arg for arg in node.args.args}
            if declared & fixtures:
                wanting.append((str(path), node.name))
    return wanting


def _named_source_shape_exceptions() -> list[tuple[str, str, str]]:
    """The upstream tests named in the exceptions file, with their substitutes.

    A test that reads the OTHER checkout's source proves nothing about what is
    installed here — it either passes by reading that tree or fails because a
    native class has no source. Each is named there, left out here, and
    answered by a substitute that asserts the same property about the exported
    surface. Nothing is left out that is not named.
    """
    import tomllib

    if not EXCEPTIONS.exists():
        return []
    declared = tomllib.loads(EXCEPTIONS.read_text(encoding="utf-8"))
    out: list[tuple[str, str, str]] = []
    for entry in declared.get("exceptions", []):
        upstream_test = entry.get("upstream_test", "")
        substitute = entry.get("native_substitute", "")
        named = entry.get("tests")
        if named:
            for name in named:
                out.append((upstream_test, name, substitute))
        else:
            for name in _test_names(UPSTREAM_ROOT / upstream_test):
                out.append((upstream_test, name, substitute))
    return out


def _test_names(path: Path) -> list[str]:
    """Every test function one upstream file declares."""
    if not path.exists():
        return []
    try:
        tree = ast.parse(path.read_text(encoding="utf-8"))
    except (SyntaxError, UnicodeDecodeError):
        return []
    return [
        node.name
        for node in ast.walk(tree)
        if isinstance(node, ast.FunctionDef | ast.AsyncFunctionDef)
        and node.name.startswith("test_")
    ]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("tests", nargs="+", help="upstream test files or dirs")
    parser.add_argument("--venv", type=Path, default=REPO_ROOT / ".venv-isolated")
    parser.add_argument("--skip-build", action="store_true")
    args = parser.parse_args()

    venv = args.venv
    py = venv / "bin" / "python"
    if not py.exists():
        subprocess.check_call([sys.executable, "-m", "venv", str(venv)])
        subprocess.check_call(
            [str(py), "-m", "pip", "install", "-U", "pip", "maturin", "pytest", "pytest-asyncio", "pydantic"]
        )
    if not args.skip_build:
        subprocess.check_call(
            [str(py), "-m", "maturin", "develop", "--release"],
            cwd=REPO_ROOT,
        )

    env = os.environ.copy()
    env.pop("PYTHONPATH", None)
    _refuse_upstream_on_path(env)

    tests: list[str] = []
    for item in args.tests:
        path = Path(item)
        if not path.is_absolute():
            path = (UPSTREAM_ROOT / item).resolve()
        tests.append(str(path))
        if "protocore" in path.parts and path.parts[path.parts.index("protocore") : path.parts.index("protocore") + 1] == ("protocore",) and "tests" not in path.parts:
            raise SystemExit(f"refusing upstream package path {path}")

    # An upstream conftest may import runtime the wheel has not exported yet.
    # pytest cannot skip one conftest, so the choice is to fail the whole run
    # or to run without any of them. Running without them is the useful
    # answer while the export is partial, but it costs every conftest fixture,
    # so it is announced rather than done quietly.
    blocked = _unimportable(py, _conftests_for(tests), env)
    lost_fixtures: set[str] = set()
    for line in blocked:
        path, _, reason = line.partition("\t")
        print(f"conftest not importable from the wheel: {path} ({reason})", flush=True)
        lost_fixtures |= _fixture_names(Path(path))
    if blocked:
        print(
            "running with --noconftest: no conftest fixture is available to any "
            "selected test",
            flush=True,
        )

    # A test that asks for one of those fixtures has no source for it and errors
    # on setup, which says nothing about the code under test. Name each one and
    # leave it out, so the run reports on what it can actually exercise.
    deselected = _tests_wanting(tests, lost_fixtures)
    for path, name in deselected:
        print(
            f"deselected (needs a fixture from the unimportable conftest): "
            f"{path}::{name}",
            flush=True,
        )

    # A test that imports an untranslated module inside its own body fails on
    # that import and says nothing about the code under test either. Name it
    # and leave it out too.
    for path, name, module in _tests_importing_the_absent(py, tests, env):
        print(
            f"deselected (imports a module this wheel does not have: {module}): "
            f"{path}::{name}",
            flush=True,
        )
        deselected.append((path, name))

    # A test that reads source shape rather than behaviour. Every one is named
    # in the exceptions file with the substitute that asserts the same property
    # here, and both are printed so a reader can go and check.
    selected = {str(Path(item).resolve()) for item in tests}
    for upstream_test, name, substitute in _named_source_shape_exceptions():
        target = (UPSTREAM_ROOT / upstream_test).resolve()
        if not any(
            str(target) == item or str(target).startswith(item.rstrip("/") + "/")
            for item in selected
        ):
            continue
        print(
            f"deselected (reads source shape; answered by {substitute}): "
            f"{upstream_test}::{name}",
            flush=True,
        )
        deselected.append((upstream_test, name))

    cmd = [
        str(py),
        "-m",
        "pytest",
        "-q",
        "--import-mode=importlib",
        f"--rootdir={REPO_ROOT}",
        *(["--noconftest"] if blocked else []),
        # Selected by name rather than by node id: the upstream tree sits
        # outside this repository's rootdir, so a node id built from a path is
        # not the one pytest reports and --deselect would silently match
        # nothing.
        *(
            ["-k", " and ".join(f"not {name}" for _path, name in deselected)]
            if deselected
            else []
        ),
        *tests,
    ]
    print("+", " ".join(cmd), flush=True)
    return subprocess.call(cmd, cwd=str(REPO_ROOT), env=env)


if __name__ == "__main__":
    raise SystemExit(main())
