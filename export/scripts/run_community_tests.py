#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Build the native wheel and run community tests without community on sys.path."""
from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
COMMUNITY = REPO_ROOT.parent / "protocore-community"
EXCEPTIONS = REPO_ROOT / "export" / "source_shape_exceptions.toml"


def _refuse_community_on_path(env: dict[str, str]) -> None:
    pythonpath = env.get("PYTHONPATH", "")
    parts = [Path(p).resolve() for p in pythonpath.split(os.pathsep) if p]
    community_pkg = (COMMUNITY / "protocore").resolve()
    community_root = COMMUNITY.resolve()
    for part in parts:
        if part == community_pkg or part == community_root:
            raise SystemExit(
                f"refusing to put community protocore on sys.path: {part}"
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
            if directory == COMMUNITY or directory == directory.parent:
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


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("tests", nargs="+", help="community test files or dirs")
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
    _refuse_community_on_path(env)

    tests: list[str] = []
    for item in args.tests:
        path = Path(item)
        if not path.is_absolute():
            path = (COMMUNITY / item).resolve()
        tests.append(str(path))
        if "protocore" in path.parts and path.parts[path.parts.index("protocore") : path.parts.index("protocore") + 1] == ("protocore",) and "tests" not in path.parts:
            raise SystemExit(f"refusing community package path {path}")

    # A community conftest may import runtime the wheel has not exported yet.
    # pytest cannot skip one conftest, so the choice is to fail the whole run
    # or to run without any of them. Running without them is the useful
    # answer while the export is partial, but it costs every conftest fixture,
    # so it is announced rather than done quietly.
    blocked = _unimportable(py, _conftests_for(tests), env)
    for line in blocked:
        path, _, reason = line.partition("\t")
        print(f"conftest not importable from the wheel: {path} ({reason})", flush=True)
    if blocked:
        print(
            "running with --noconftest: no conftest fixture is available to any "
            "selected test",
            flush=True,
        )

    cmd = [
        str(py),
        "-m",
        "pytest",
        "-q",
        "--import-mode=importlib",
        f"--rootdir={REPO_ROOT}",
        *(["--noconftest"] if blocked else []),
        *tests,
    ]
    print("+", " ".join(cmd), flush=True)
    return subprocess.call(cmd, cwd=str(REPO_ROOT), env=env)


if __name__ == "__main__":
    raise SystemExit(main())
