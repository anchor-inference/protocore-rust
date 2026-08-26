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

    cmd = [
        str(py),
        "-m",
        "pytest",
        "-q",
        "--import-mode=importlib",
        f"--rootdir={REPO_ROOT}",
        *tests,
    ]
    print("+", " ".join(cmd), flush=True)
    return subprocess.call(cmd, cwd=str(REPO_ROOT), env=env)


if __name__ == "__main__":
    raise SystemExit(main())
