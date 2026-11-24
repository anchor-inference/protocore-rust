#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Ask the pin again for a golden file and compare it with the tree's.

A golden file under ``export/gate/golden/`` is what the pinned package
answered; the Rust tests replay it on the crate, so a golden file written
from anything but the pin would make them check the crate against itself.
``check`` runs the file's generator again - in an interpreter with the gate's
lock (``export/gate/requirements.lock``) at the reference's version or at one
of its ``matrix`` versions, with the pinned checkout on ``sys.path`` - and
the file must come out byte for byte. A generator's ``--check`` calls it::

    python3 export/gate/golden_cases/json_utils.py --check

A check whose inputs - the golden file, the generator and the other scripts
of ``export/scripts/`` and ``export/gate/golden_cases/`` it may import, the
arguments, the lock, the reference environment, the pinned tree - are those of
a check that passed before is not run again: the pin does not move, so the
same question asks the same answer. ``GATE_FRESH=1`` asks every time.
"""
from __future__ import annotations

import fcntl
import hashlib
import os
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "export" / "scripts"
GOLDEN = REPO_ROOT / "export" / "gate" / "golden"
LOCK = REPO_ROOT / "export" / "gate" / "requirements.lock"
REFERENCE_ENV = REPO_ROOT / "export" / "gate" / "reference_env.toml"
VENVS = REPO_ROOT / "target" / "gate"
#: Where the passed checks are noted. On the CI (``GATE_REFERENCE_CACHE``, set by scripts/gate_container.sh) a
#: directory of the trust class's cache that the runner's cleaning of ``target/`` leaves alone; else ``target/``.
STAMPS = (Path(os.environ["GATE_REFERENCE_CACHE"]) / "golden-checked" if os.environ.get("GATE_REFERENCE_CACHE")
          else REPO_ROOT / "target" / "gate" / "golden-checked")

sys.path.insert(0, str(SCRIPTS))


def python_for(version: str | None) -> str:
    """An interpreter with the gate's lock: the reference's (``None``) or a matrix version."""
    from gen_model_meta import _uv, reader_python  # noqa: PLC0415

    if version is None:
        return reader_python()
    spec = tomllib.loads(REFERENCE_ENV.read_text(encoding="utf-8"))
    if version not in spec.get("matrix", []):
        raise SystemExit(f"{version} is not a version of {REFERENCE_ENV.name}'s matrix")
    venv = VENVS / f"venv-golden-{version}"
    py = venv / "bin" / "python"
    stamp = venv / "lock.sha256"
    wanted = hashlib.sha256(LOCK.read_bytes() + version.encode()).hexdigest()
    if py.exists() and stamp.exists() and stamp.read_text().strip() == wanted:
        return str(py)
    VENVS.mkdir(parents=True, exist_ok=True)
    # Checks run side by side (_gate_checks.py): one makes the venv, the others wait for it.
    with (VENVS / f"venv-golden-{version}.lock").open("a+") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        if py.exists() and stamp.exists() and stamp.read_text().strip() == wanted:
            return str(py)
        uv = _uv()
        subprocess.check_call([uv, "venv", "-q", "--clear", "--no-python-downloads", "--python", version, str(venv)])
        subprocess.check_call([uv, "pip", "install", "-q", "--python", str(py), "--require-hashes", "-r", str(LOCK)])
        stamp.write_text(wanted + "\n")
    return str(py)


def _code_digest() -> bytes:
    """What every generator may import: the scripts and the case files, by content."""
    digest = hashlib.sha256()
    files = sorted([*SCRIPTS.glob("*.py"), *(REPO_ROOT / "export" / "gate" / "golden_cases").glob("*.py")])
    for path in files:
        digest.update(path.relative_to(REPO_ROOT).as_posix().encode() + b"\0" + hashlib.sha256(path.read_bytes()).digest())
    return digest.digest()


def _inputs(golden: Path, generator: Path, tree: Path, version: str | None, args: list[str], to_file: bool) -> str:
    digest = hashlib.sha256()
    for part in (golden.read_bytes(), generator.read_bytes(), LOCK.read_bytes(), REFERENCE_ENV.read_bytes(),
                 str(tree).encode(), (version or "reference").encode(), "\0".join(args).encode(), _code_digest(),
                 str(int(to_file)).encode()):
        digest.update(hashlib.sha256(part).digest())
    return digest.hexdigest()


def check(generator: str, golden: str, args: list[str], *, version: str | None = None,
          to_file: bool = False) -> int:
    """Run ``generator`` (a path under the repository) on the pin and compare its
    output with ``export/gate/golden/<golden>``. ``args`` may name ``{tree}``
    (the pinned checkout) and ``{out}`` (where the generator writes, when
    ``to_file``; otherwise its standard output is the file)."""
    from _upstream import pinned_tree  # noqa: PLC0415

    tree = pinned_tree()
    script = REPO_ROOT / generator
    want = GOLDEN / golden
    stamp = STAMPS / f"{golden}.ok"
    inputs = _inputs(want, script, tree, version, args, to_file)
    if not os.environ.get("GATE_FRESH") and stamp.exists() and stamp.read_text().strip() == inputs:
        print(f"ok    {want.relative_to(REPO_ROOT)}: as the pin answered (reused: same file, generator, scripts, "
              f"arguments, lock and pin)")
        return 0
    python = python_for(version)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PYTHON", "VIRTUAL_ENV"))}
    env.update({"PYTHONDONTWRITEBYTECODE": "1", "PYTHONHASHSEED": "0", "PYTHONPATH": str(tree)})
    VENVS.mkdir(parents=True, exist_ok=True)
    # Inside the tree: a generator may name its output relative to it.
    with tempfile.TemporaryDirectory(dir=VENVS, prefix="golden-") as tmp:
        out = Path(tmp) / golden
        argv = [a.format(tree=tree, out=out) for a in args]
        run = subprocess.run([python, "-P", str(script), *argv], capture_output=True, env=env, cwd=str(REPO_ROOT))
        if run.returncode != 0:
            sys.stderr.write(run.stderr.decode("utf-8", "replace")[-4000:])
            print(f"FAIL  {generator} exited {run.returncode} on the pin")
            return 1
        got = out.read_bytes() if to_file else run.stdout
    have = want.read_bytes()
    if got != have:
        mine, theirs = have.decode("utf-8", "replace").splitlines(), got.decode("utf-8", "replace").splitlines()
        first = next((i for i, (a, b) in enumerate(zip(mine, theirs)) if a != b), min(len(mine), len(theirs)))
        print(f"FAIL  {want.relative_to(REPO_ROOT)} is not what the pin answers ({len(mine)} lines in the tree, "
              f"{len(theirs)} from the pin, first difference at line {first + 1}); run the generator to rewrite it")
        return 1
    STAMPS.mkdir(parents=True, exist_ok=True)
    stamp.write_text(inputs + "\n")
    print(f"ok    {want.relative_to(REPO_ROOT)}: {len(have.splitlines())} lines, as the pin answers "
          f"(python {version or 'reference'})")
    return 0
