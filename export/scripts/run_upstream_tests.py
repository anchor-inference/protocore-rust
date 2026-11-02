#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Build the native wheel and run the upstream tests at the pin against it.

The tests are read from an export of the pinned upstream commit (see
``_upstream.py``), never from the checkout's working tree, and run in an
isolated venv that has the wheel and not the upstream package on ``sys.path``.

What is left out is left out by exact location: a file plus a test's qualified
name, matched by ``_gate_plugin.py`` — not by a ``-k`` substring that also
drops every test whose name contains the excluded one. Three kinds of test
cannot say anything about this wheel and are counted rather than run:

* the source-shape tests named in ``export/source_shape_exceptions.toml``;
* tests this wheel cannot load — a test file that fails to import, a test that
  imports a module the wheel does not export, a test that needs a fixture from
  a conftest the wheel cannot import.

The first kind is expected and does not fail the gate. The second is a gap in
the export: every one is listed, counted, and fails the gate unless
``--allow-missing`` says the gap is known. A named exception that matches no
test also fails the gate, because it no longer names what it claims to.

A test that skips itself is a gap of the same kind unless the reference takes
the same skip, and so is an expected failure (``xfail``), whichever way it
turns out: every skipped, xfailed and xpassed test must be named for that
outcome, with the reason the reference has the same one, in
``export/allowed_skips.toml``, and any other fails the gate. So does an entry
there that no longer names a collected test, or that says the reference takes
its outcome on every run when this run did not.

The run answers for the pin. ``PROTOCORE_UPSTREAM_REV`` runs the same suite
against another commit, which is how a replay step checks the commit it is
about to absorb; such a run is not a gate, says so on its result line, and
exits 2 even when every test passes.

A build records what the extension was built from (HEAD, a digest of the
sources it is built from, and the extension file's own digest) in
``target/upstream-gate/wheel-source.json``. ``--skip-build`` runs against the
installed extension only when that record matches the tree and the file;
otherwise it refuses, since the tests would answer for another build.

The run ends with a compact block: the pin, then passed / failed / errors /
deselected / skipped, and the missing tests and unimportable files.
"""
from __future__ import annotations

import argparse
import ast
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
from _upstream import (  # noqa: E402
    pin,
    pinned_tree,
    tree_commit,
    tree_differences,
    upstream_checkout,
)

# The export of the pin the tests are read from. Set by main() once the wheel
# is built, so the export is verified after the build rather than before it.
UPSTREAM_ROOT = Path()
EXCEPTIONS = REPO_ROOT / "export" / "source_shape_exceptions.toml"
ALLOWED_SKIPS = REPO_ROOT / "export" / "allowed_skips.toml"
GATE_DIR = REPO_ROOT / "target" / "upstream-gate"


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


def _named_source_shape_exceptions() -> list[tuple[str, str | None, str]]:
    """The upstream tests named in the exceptions file, with their substitutes.

    A test that reads the OTHER checkout's source proves nothing about what is
    installed here — it either passes by reading that tree or fails because a
    native class has no source. Each is named there, left out here, and
    answered by a substitute that asserts the same property about the exported
    surface. Nothing is left out that is not named. An entry without ``tests``
    names the whole file (``None``).
    """
    import tomllib

    if not EXCEPTIONS.exists():
        return []
    declared = tomllib.loads(EXCEPTIONS.read_text(encoding="utf-8"))
    out: list[tuple[str, str | None, str]] = []
    for entry in declared.get("exceptions", []):
        upstream_test = entry.get("upstream_test", "")
        substitute = entry.get("native_substitute", "")
        named = entry.get("tests")
        if named:
            for name in named:
                out.append((upstream_test, name, substitute))
        else:
            out.append((upstream_test, None, substitute))
    return out


# What each kind of entry in export/allowed_skips.toml allows: the pytest
# outcome it names, and the values its ``when`` may take.
_OUTCOME_TABLES = {"skips": "skipped", "xfails": "xfailed", "xpasses": "xpassed"}
_WHEN = ("always", "sometimes")


def _allowed_outcomes() -> dict[tuple[str, str, str], str]:
    """The outcomes the reference takes too: (outcome, file, name) -> when.

    ``skipped`` for a skip, ``xfailed`` / ``xpassed`` for a test the reference
    marks as expected to fail, and ``when`` says whether the reference takes
    it on every run (``always``) or only some (``sometimes``, a race).
    """
    import tomllib

    if not ALLOWED_SKIPS.exists():
        return {}
    declared = tomllib.loads(ALLOWED_SKIPS.read_text(encoding="utf-8"))
    unknown = set(declared) - set(_OUTCOME_TABLES)
    if unknown:
        raise SystemExit(f"{ALLOWED_SKIPS}: unknown tables {sorted(unknown)}")
    allowed: dict[tuple[str, str, str], str] = {}
    for table, outcome in _OUTCOME_TABLES.items():
        for entry in declared.get(table, []):
            reason = " ".join(entry.get("reason", "").split())
            if not reason:
                raise SystemExit(f"{ALLOWED_SKIPS}: {entry} gives no reason")
            when = entry.get("when")
            if when not in _WHEN:
                raise SystemExit(
                    f"{ALLOWED_SKIPS}: {entry} needs when = one of {list(_WHEN)}"
                )
            for name in entry.get("tests", []):
                allowed[(outcome, entry["upstream_test"], name)] = when
    return allowed


def _upstream_location(nodeid: str) -> tuple[str, str]:
    """(file relative to the upstream root, qualified name) of a node id."""
    path, _, rest = nodeid.partition("::")
    name = rest.split("[", 1)[0]
    resolved = Path(path) if Path(path).is_absolute() else REPO_ROOT / path
    try:
        rel = resolved.resolve().relative_to(UPSTREAM_ROOT.resolve()).as_posix()
    except ValueError:
        rel = path
    return rel, name


def _outcome_check(
    summary: dict, selected: list[Path] | None = None
) -> tuple[list[tuple[str, str]], list[str]]:
    """Outcomes nothing allows, and allowed outcomes that no longer happen.

    Every skipped, xfailed and xpassed test must be named for that outcome in
    ``export/allowed_skips.toml``; each one that is not is returned as
    ``(outcome, node id)``. An entry is stale when its test is no longer
    collected at all, or when it says ``always`` and the run did not take it;
    each stale entry is returned as a line naming it. Only entries for a file
    inside ``selected`` (default: the whole suite) can be stale, so a run of
    part of the suite does not fail on the rest.
    """
    allowed = _allowed_outcomes()
    unexpected: list[tuple[str, str]] = []
    taken: set[tuple[str, str, str]] = set()
    for outcome in _OUTCOME_TABLES.values():
        for nodeid in summary.get(outcome, []):
            key = (outcome, *_upstream_location(nodeid))
            if key in allowed:
                taken.add(key)
            else:
                unexpected.append((outcome, nodeid))
    collected = {_upstream_location(nodeid) for nodeid in summary.get("collected", [])}
    stale: list[str] = []
    for key, when in sorted(allowed.items()):
        outcome, path, name = key
        if selected is not None:
            target = (UPSTREAM_ROOT / path).resolve()
            if not any(target == item or target.is_relative_to(item) for item in selected):
                continue
        if (path, name) not in collected:
            stale.append(f"{outcome} {path}::{name} (no such test is collected)")
        elif when == "always" and key not in taken:
            stale.append(f"{outcome} {path}::{name} (always, but not taken in this run)")
    return unexpected, stale


def _venv_env(venv: Path) -> dict[str, str]:
    """The environment a tool of the gate venv expects: maturin needs VIRTUAL_ENV."""
    env = os.environ.copy()
    env["VIRTUAL_ENV"] = str(venv)
    env["PATH"] = os.pathsep.join([str(venv / "bin"), env.get("PATH", "")])
    env.pop("PYTHONHOME", None)
    env.pop("CONDA_PREFIX", None)
    return env


def _ensure_venv(venv: Path) -> Path:
    py = venv / "bin" / "python"
    if py.exists():
        return py
    uv = shutil.which("uv")
    packages = ["maturin", "pytest", "pytest-asyncio", "pydantic"]
    if uv:
        subprocess.check_call([uv, "venv", "--python", "3.12", str(venv)])
        subprocess.check_call([uv, "pip", "install", "--python", str(py), *packages])
    else:
        subprocess.check_call([sys.executable, "-m", "venv", str(venv)])
        subprocess.check_call([str(py), "-m", "pip", "install", "-U", "pip", *packages])
    return py


def _resolve_tests(items: list[str]) -> list[str]:
    """Test paths inside the pinned tree.

    A relative path is relative to the upstream root (``tests``,
    ``tests/unit``). A path into the upstream checkout is mapped onto the same
    path of the pinned export, so the run cannot pick up the checkout's
    working tree by accident.
    """
    checkout = upstream_checkout()
    pinned = UPSTREAM_ROOT.resolve()
    tests: list[str] = []
    for item in items:
        given = Path(item)
        as_given = given if given.is_absolute() else Path.cwd() / given
        as_given = as_given.resolve()
        if as_given.is_relative_to(pinned):
            path = as_given
        elif as_given.is_relative_to(checkout) and as_given.exists():
            path = pinned / as_given.relative_to(checkout)
        elif not given.is_absolute():
            path = (pinned / given).resolve()
        else:
            raise SystemExit(f"{item} is not inside the upstream tree {pinned}")
        if not path.exists():
            raise SystemExit(f"no {path.relative_to(pinned)} at the pin")
        rel = path.relative_to(pinned)
        if rel.parts and rel.parts[0] == "protocore":
            raise SystemExit(f"refusing upstream package path {path}")
        tests.append(str(path))
    return tests


# What the extension is built from. An edit to any of these after the build
# makes the installed extension something other than this tree.
WHEEL_INPUTS = ("crates", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "pyproject.toml")
WHEEL_STAMP = GATE_DIR / "wheel-source.json"


def _wheel_source() -> dict[str, str]:
    """HEAD and a digest of every file the extension is built from.

    The digest covers the working tree, tracked and untracked files alike
    (ignored ones aside), so an uncommitted edit changes it as a commit does.
    """
    def git(*args: str) -> str:
        return subprocess.check_output(["git", *args], cwd=REPO_ROOT, text=True)

    head = git("rev-parse", "HEAD").strip()
    listed = git(
        "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", *WHEEL_INPUTS
    )
    digest = hashlib.sha256()
    for rel in sorted({path for path in listed.split("\0") if path}):
        path = REPO_ROOT / rel
        content = path.read_bytes() if path.is_file() else b"<absent>"
        digest.update(rel.encode() + b"\0" + hashlib.sha256(content).digest())
    return {"head": head, "source": digest.hexdigest()}


def _extension_digest(py: Path, env: dict[str, str]) -> str:
    """sha256 of the extension module the gate venv imports."""
    out = subprocess.run(
        [str(py), "-c", "import protocore._rs as n; print(n.__file__)"],
        capture_output=True,
        text=True,
        env=env,
        cwd=str(REPO_ROOT),
    )
    if out.returncode != 0:
        raise SystemExit(f"the gate venv cannot import the extension:\n{out.stderr}")
    return hashlib.sha256(Path(out.stdout.strip()).read_bytes()).hexdigest()


def _stamp_wheel(py: Path, env: dict[str, str], before: dict[str, str]) -> str:
    """Record what the extension just built was built from.

    ``before`` is the source as the build started; a source that changed
    while it ran leaves the extension built from neither, and no stamp.
    """
    if _wheel_source() != before:
        raise SystemExit("the sources changed while the extension was building; build again")
    stamp = {**before, "extension": _extension_digest(py, env)}
    GATE_DIR.mkdir(parents=True, exist_ok=True)
    WHEEL_STAMP.write_text(json.dumps(stamp, indent=2) + "\n", encoding="utf-8")
    return f"{stamp['head'][:12]} (built in this run)"


def _verify_wheel_stamp(py: Path, env: dict[str, str]) -> str:
    """Refuse an installed extension that was not built from this tree.

    With ``--skip-build`` the tests answer for whatever extension is
    installed; that is this tree only if the stamp the last build wrote names
    the same sources and the same extension file.
    """
    if not WHEEL_STAMP.exists():
        raise SystemExit(
            f"--skip-build: no {WHEEL_STAMP.relative_to(REPO_ROOT)}; the installed "
            "extension was not built by this script, so nothing says what it was "
            "built from. Run without --skip-build."
        )
    stamp = json.loads(WHEEL_STAMP.read_text(encoding="utf-8"))
    now = _wheel_source()
    problems = []
    if stamp.get("source") != now["source"]:
        problems.append(
            f"it was built from {stamp.get('head', '?')[:12]} with other sources than "
            f"the tree now has (HEAD {now['head'][:12]})"
        )
    if stamp.get("extension") != _extension_digest(py, env):
        problems.append("the installed extension file is not the one that build produced")
    if problems:
        raise SystemExit(
            "--skip-build: the installed extension is not this tree's: "
            + "; ".join(problems)
            + ". Run without --skip-build."
        )
    return f"{now['head'][:12]} (installed build verified against the tree)"


def _check_wheel_is_imported(py: Path, env: dict[str, str]) -> None:
    """``import protocore`` in the gate venv must load this tree's package.

    The package comes from this tree, its extension is ``protocore._rs`` — a
    shared object inside that package — and no other extension file sits
    beside it: a leftover ``_native*.so`` would be importable in place of a
    facade module.
    """
    probe = (
        "import protocore, protocore._rs as rs\n"
        "print(protocore.__file__)\n"
        "print(rs.__file__)\n"
    )
    out = subprocess.run(
        [str(py), "-c", probe],
        capture_output=True,
        text=True,
        env=env,
        cwd=str(REPO_ROOT),
    )
    if out.returncode != 0:
        raise SystemExit(f"the gate venv cannot import the wheel:\n{out.stderr}")
    package_file, extension_file = (Path(line).resolve() for line in out.stdout.split())
    if not package_file.is_relative_to((REPO_ROOT / "python").resolve()):
        raise SystemExit(f"the gate venv imports protocore from {package_file}, not from this tree")
    package_dir = package_file.parent
    if extension_file.parent != package_dir or not extension_file.name.startswith("_rs."):
        raise SystemExit(f"protocore._rs is {extension_file}, not the extension of {package_dir}")
    if not extension_file.name.endswith(".so"):
        raise SystemExit(f"protocore._rs is {extension_file}, not a built extension module")
    strays = sorted(str(p) for p in package_dir.rglob("_native*.so"))
    if strays:
        raise SystemExit(f"an old extension file sits in the package: {strays}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument(
        "tests", nargs="*", default=["tests"],
        help="upstream test files or dirs, relative to the upstream root (default: tests)",
    )
    parser.add_argument("--venv", type=Path, default=REPO_ROOT / ".venv-isolated")
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument(
        "--allow-missing", action="store_true",
        help="report tests the wheel cannot load without failing the gate",
    )
    args = parser.parse_args()

    venv = args.venv.resolve()
    py = _ensure_venv(venv)
    venv_env = _venv_env(venv)
    if not args.skip_build:
        WHEEL_STAMP.unlink(missing_ok=True)
        before = _wheel_source()
        subprocess.check_call(
            [str(py), "-m", "maturin", "develop", "--release"],
            cwd=REPO_ROOT,
            env=venv_env,
        )
        wheel = _stamp_wheel(py, venv_env, before)
    else:
        wheel = _verify_wheel_stamp(py, venv_env)
    print(f"extension built from {wheel}", flush=True)

    # The export is verified against the commit here, after the build, and
    # once more after the tests: a file that changed while the wheel was
    # building or the tests were running is not read as the pin.
    global UPSTREAM_ROOT
    UPSTREAM_ROOT = pinned_tree()
    env = dict(venv_env)
    env.pop("PYTHONPATH", None)
    # Neither the test files nor the modules they import leave bytecode in
    # the export, which must stay byte-for-byte the commit's tree.
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    # Nor may they read bytecode kept outside it: under a pycache prefix the
    # interpreter takes `.pyc` files for the export from another directory,
    # which the comparison with the commit never sees, and a stale one there
    # still matches the export's timestamps.
    env.pop("PYTHONPYCACHEPREFIX", None)
    _refuse_upstream_on_path(env)
    _check_wheel_is_imported(py, env)
    sha = tree_commit(UPSTREAM_ROOT)
    tests = _resolve_tests(args.tests)

    # An upstream conftest may import runtime the wheel has not exported yet.
    # pytest cannot skip one conftest, so the choice is to fail the whole run
    # or to run without any of them. Running without them costs every conftest
    # fixture, so the tests that need one are counted as missing.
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

    deselect: list[dict[str, str | None]] = []
    missing: list[str] = []
    for path, name in _tests_wanting(tests, lost_fixtures):
        reason = "needs a fixture from the unimportable conftest"
        print(f"missing ({reason}): {path}::{name}", flush=True)
        deselect.append({"path": path, "name": name, "reason": reason})
        missing.append(f"{path}::{name}")
    for path, name, module in _tests_importing_the_absent(py, tests, env):
        reason = f"imports a module this wheel does not have: {module}"
        print(f"missing ({reason}): {path}::{name}", flush=True)
        deselect.append({"path": path, "name": name, "reason": reason})
        missing.append(f"{path}::{name}")

    # A test that reads source shape rather than behaviour. Every one is named
    # in the exceptions file with the substitute that asserts the same property
    # here, and both are printed so a reader can go and check.
    selected = [Path(item) for item in tests]
    named = 0
    for upstream_test, name, substitute in _named_source_shape_exceptions():
        target = (UPSTREAM_ROOT / upstream_test).resolve()
        if not any(target == item or target.is_relative_to(item) for item in selected):
            continue
        where = f"{upstream_test}::{name}" if name else upstream_test
        print(f"deselected (reads source shape; answered by {substitute}): {where}", flush=True)
        deselect.append({"path": str(target), "name": name, "reason": "source shape"})
        named += 1

    GATE_DIR.mkdir(parents=True, exist_ok=True)
    spec_path = GATE_DIR / "spec.json"
    summary_path = GATE_DIR / "summary.json"
    summary_path.unlink(missing_ok=True)
    spec_path.write_text(
        json.dumps({"deselect": deselect, "summary": str(summary_path)}, indent=2),
        encoding="utf-8",
    )
    env["PROTOCORE_GATE_SPEC"] = str(spec_path)
    # Only the plugin's own directory goes on the path, never the upstream tree.
    env["PYTHONPATH"] = str(SCRIPTS)
    _refuse_upstream_on_path(env)

    cmd = [
        str(py),
        "-m",
        "pytest",
        "-q",
        "-p",
        "_gate_plugin",
        "-p",
        "no:cacheprovider",
        "--import-mode=importlib",
        f"--rootdir={REPO_ROOT}",
        "--continue-on-collection-errors",
        *(["--noconftest"] if blocked else []),
        *tests,
    ]
    print("+", " ".join(cmd), flush=True)
    status = subprocess.call(cmd, cwd=str(REPO_ROOT), env=env)
    changed = tree_differences(UPSTREAM_ROOT, sha)
    for line in changed[:20]:
        print(f"the export changed during the run: {line}", flush=True)
    return _report(
        sha, status, summary_path, missing, named, args.allow_missing, changed, wheel,
        [item.resolve() for item in selected],
    )


def _report(
    sha: str,
    status: int,
    summary_path: Path,
    missing: list[str],
    named: int,
    allow_missing: bool,
    export_changed: list[str],
    wheel: str = "",
    selected: list[Path] | None = None,
) -> int:
    if not summary_path.exists():
        print(f"pytest exited {status} without a summary", flush=True)
        return status or 1
    summary = json.loads(summary_path.read_text(encoding="utf-8"))
    counts = summary["counts"]
    unimportable = summary["collection_errors"]
    unmatched = summary["unmatched_deselections"]
    for nodeid in summary["failed"]:
        print(f"failed: {nodeid}")
    for nodeid in summary["errors"]:
        print(f"error: {nodeid}")
    for nodeid in unimportable:
        print(f"unimportable test file: {nodeid}")
    for entry in unmatched:
        where = f"{entry['path']}::{entry['name']}" if entry["name"] else entry["path"]
        print(f"deselection matched no test ({entry['reason']}): {where}")
    unexpected_outcomes, stale_outcomes = _outcome_check(summary, selected)
    not_allowed = set(unexpected_outcomes)
    for outcome in _OUTCOME_TABLES.values():
        for nodeid in summary.get(outcome, []):
            verdict = "not allowed" if (outcome, nodeid) in not_allowed else "allowed"
            print(f"{outcome} ({verdict} by export/allowed_skips.toml): {nodeid}")
    for line in stale_outcomes:
        print(f"stale entry in export/allowed_skips.toml: {line}")

    gap = len(missing) + len(unimportable)
    broken = (
        counts["failed"]
        or counts["errors"]
        or unmatched
        or unexpected_outcomes
        or stale_outcomes
        or export_changed
        or status not in (0, 1)
    )
    ok = not broken and (allow_missing or gap == 0)
    pinned = pin()
    at_pin = sha == pinned
    print()
    print("== upstream gate ==")
    label = "" if at_pin else f"  (not the pin {pinned[:12]}: PROTOCORE_UPSTREAM_REV)"
    print(f"upstream commit    {sha}{label}")
    print(f"extension from     {wheel}")
    print(f"passed             {counts['passed']}")
    print(f"failed             {counts['failed']}")
    print(f"errors             {counts['errors']}")
    print(f"deselected         {counts['deselected']}  (named source-shape entries: {named})")
    def not_allowed_of(outcome: str) -> int:
        return sum(1 for kind, _ in unexpected_outcomes if kind == outcome)

    print(f"skipped            {counts['skipped']}  (not allowed: {not_allowed_of('skipped')})")
    print(
        f"xfailed / xpassed  {counts['xfailed']} / {counts['xpassed']}"
        f"  (not allowed: {not_allowed_of('xfailed')} / {not_allowed_of('xpassed')})"
    )
    print(f"stale allowances   {len(stale_outcomes)}")
    print(f"missing tests      {len(missing)}")
    print(f"unimportable files {len(unimportable)}")
    print(f"stale exceptions   {len(unmatched)}")
    print(f"export changed     {len(export_changed)}  (files of the pinned export, after the run)")
    allowed = " (allowed by --allow-missing)" if allow_missing and gap else ""
    if not at_pin:
        # Another commit was asked for: the tests answer for it, but this is
        # not the gate, and it must not read as one.
        verdict = "tests pass" if ok else "tests fail"
        print(f"result             NOT A GATE ({verdict} at {sha[:12]}, not the pin){allowed}")
        return 2 if ok else 1
    print(f"result             {'PASS' if ok else 'FAIL'}{allowed}")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
