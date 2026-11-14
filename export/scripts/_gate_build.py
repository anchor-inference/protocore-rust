#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The wheels of the gate, built once and kept by what they were built from.

A release wheel (fat LTO, one codegen unit) takes ten minutes to build. The
gate needs two - the one it runs the suite and the benchmark on (feature
``gate``) and the one a release ships (no feature) - and every gate run and
every unit gate asks for them again. A wheel is a function of the files
``maturin`` reads, so the gate keeps each wheel under a key of those files and
builds it only when the key is new:

* the **inputs** are every file of the tree except the ones that cannot reach
  a wheel: the top-level entries ``docs``, ``export``, ``scripts``, ``bench``,
  ``.github``, the Markdown of the repository's front and ``clippy.toml``, and
  the ``tests``, ``benches`` and ``examples`` of each crate (the extension is
  its library). What is left - ``crates/*/src``, the manifests, ``python``,
  ``Cargo.lock``, ``pyproject.toml``, ``rust-toolchain.toml``, the licence files
  and anything new a tree adds, which counts until someone says it does not -
  is hashed by its git object ids at ``HEAD``;
* the **profile** is what the build does with them: the cargo features, the
  interpreter, ``rustc -vV``, ``maturin --version`` and the compiler
  environment (``RUSTFLAGS``, ``CARGO_PROFILE_*``, ...). The release profile's
  settings live in ``Cargo.toml``, an input;
* a tree with any uncommitted or untracked path has no key: its
  wheel is built, used for this run and never kept (the gate fails such a tree
  anyway - the wheel answers for a commit only).

The wheel is built in a cargo target directory of its own (``target/gate/
cargo-<kind>``) so the two builds run together, and while the gate's own
``cargo clippy`` and ``cargo test`` hold ``target/``. ``flock`` on a lock per
kind makes a second process that asks for the same wheel wait for the first.
``GATE_FRESH=1`` builds every wheel again.
"""
from __future__ import annotations

import fcntl
import hashlib
import os
import re
import shutil
import subprocess
import sys
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]

#: Top-level entries no wheel is made of.
NOT_INPUTS = frozenset({"docs", "export", "scripts", "bench", ".github", "README.md", "CONTRIBUTING.md",
                        "SECURITY.md", "CHANGELOG.md", "clippy.toml", "deny.toml"})
#: Directories of a crate its library, which is what the wheel carries, is not made of.
NOT_LIBRARY = ("tests", "benches", "examples")
_CRATE_SIDE = re.compile(r"crates/[^/]+/(?:" + "|".join(NOT_LIBRARY) + r")/")
#: Environment variables that change what a compiler makes of the same files: the compiler's and the linker's
#: own, every ``CARGO_*`` (profile, target, flags, config overrides), ``MATURIN_*``, ``PYO3_*`` and
#: ``PROTOCORE_*`` - except what only says where things are kept or how a run is shown.
BUILD_ENV_PREFIXES = ("RUSTFLAGS", "RUSTC", "RUSTDOC", "RUSTUP_TOOLCHAIN", "CARGO", "MATURIN_", "PYO3_", "PROTOCORE_",
                      "CC", "CXX", "CFLAGS", "CXXFLAGS", "LDFLAGS", "SOURCE_DATE_EPOCH")
BUILD_ENV_NOT_INPUTS = frozenset({
    "CARGO_BUILD_JOBS", "CARGO_TARGET_DIR", "CARGO_HOME", "CARGO_INCREMENTAL", "CARGO_TERM_COLOR",
    "CARGO_TERM_PROGRESS_WHEN", "CARGO_TERM_PROGRESS_WIDTH", "CARGO_TERM_VERBOSE", "CARGO_NET_OFFLINE",
    "CARGO_NET_RETRY", "CARGO_HTTP_TIMEOUT", "CARGO_LOG", "CARGO_BUILD_BUILD_DIR", "CARGO_BUILD_TARGET_DIR",
    "PROTOCORE_GATE_CACHE", "PROTOCORE_PINNED_DIR", "PROTOCORE_PINNED_TREE", "PROTOCORE_UPSTREAM",
    "PROTOCORE_UPSTREAM_REV", "PROTOCORE_GATE_SPEC"})
#: Format of the cache; a change of how a key is made bumps it.
FORMAT = "1"
#: Wheels of one kind kept besides the newest.
KEEP = 2


def cache_root() -> Path:
    """Where wheels and the reference result are kept: ``PROTOCORE_GATE_CACHE``, else ``target/gate/cache``."""
    env = os.environ.get("PROTOCORE_GATE_CACHE")
    root = Path(env).expanduser().resolve() if env else _target_dir() / "gate" / "cache"
    root.mkdir(parents=True, exist_ok=True)
    return root


def _target_dir() -> Path:
    env = os.environ.get("CARGO_TARGET_DIR")
    return Path(env).expanduser().resolve() if env else REPO_ROOT / "target"


def cargo_target_dir(kind: str) -> Path:
    """The cargo target directory the wheel of ``kind`` is built in."""
    return _target_dir() / "gate" / f"cargo-{kind}"


@contextmanager
def locked(name: str) -> Iterator[None]:
    """An exclusive ``flock`` on ``<cache>/<name>.lock``, held until the block ends."""
    with (cache_root() / f"{name}.lock").open("a+") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(handle, fcntl.LOCK_UN)


def _git(*args: str) -> subprocess.CompletedProcess:
    env = {**os.environ, "GIT_NO_REPLACE_OBJECTS": "1"}
    return subprocess.run(["git", "-C", str(REPO_ROOT), *args], capture_output=True, text=True, env=env)


def _is_input(path: str) -> bool:
    return path.split("/", 1)[0] not in NOT_INPUTS and not _CRATE_SIDE.match(path)


def input_digest() -> tuple[str | None, list[str]]:
    """The digest of the wheel's inputs at ``HEAD``, and the input paths that are not what ``HEAD`` holds.

    ``(None, ...)`` when the tree cannot be keyed: not a git tree, or a path is
    modified or untracked (the second element names up to ten).
    """
    tree = _git("ls-tree", "-r", "-z", "HEAD")
    if tree.returncode != 0:
        return None, ["git cannot read this tree"]
    entries = []
    for line in tree.stdout.split("\0"):
        meta, _, path = line.partition("\t")
        if path and _is_input(path):
            entries.append(f"{path} {meta.split()[2]}")
    # Any path git reports - an input or not - is a tree that is not a commit: no key.
    status = _git("status", "--porcelain=v1", "--untracked-files=all")
    if status.returncode != 0:
        return None, ["git status failed"]
    dirty = [line for line in status.stdout.splitlines() if line.strip()]
    if dirty:
        return None, dirty[:10]
    return hashlib.sha256("\n".join(entries).encode()).hexdigest(), []


def _tool(*argv: str) -> str:
    try:
        run = subprocess.run(list(argv), capture_output=True, text=True)
    except OSError:
        return "(missing)"
    return (run.stdout + run.stderr).strip()


def profile_digest(kind: str, features: str | None, python: str) -> str:
    """What the build does with the inputs: features, interpreter, compiler, tools, environment."""
    env = sorted(f"{k}={v}" for k, v in os.environ.items()
                 if k.startswith(BUILD_ENV_PREFIXES) and k not in BUILD_ENV_NOT_INPUTS)
    parts = [FORMAT, kind, f"features={features or ''}", f"python={python}", _tool("rustc", "-vV"),
             _tool("cargo", "--version"), _tool("maturin", "--version"), *env]
    return hashlib.sha256("\n".join(parts).encode()).hexdigest()


def wheel_key(kind: str, features: str | None, python: str) -> tuple[str | None, list[str]]:
    """The key of a wheel, or ``None`` and why it has none."""
    if os.environ.get("GATE_FRESH"):
        return None, ["GATE_FRESH is set"]
    inputs, dirty = input_digest()
    if inputs is None:
        return None, dirty
    return hashlib.sha256((inputs + profile_digest(kind, features, python)).encode()).hexdigest()[:24], []


def lookup(kind: str, key: str) -> Path | None:
    folder = cache_root() / "wheels" / kind / key
    wheels = sorted(folder.glob("*.whl")) if folder.is_dir() else []
    return wheels[0] if len(wheels) == 1 and (folder / "ok").exists() else None


def _keep(kind: str, key: str) -> None:
    """Keep the newest ``KEEP`` wheels of a kind; a wheel is a hundred megabytes with its target."""
    base = cache_root() / "wheels" / kind
    others = sorted((p for p in base.iterdir() if p.is_dir() and p.name != key), key=lambda p: p.stat().st_mtime,
                    reverse=True)
    for stale in others[KEEP - 1:]:
        shutil.rmtree(stale, ignore_errors=True)


def obtain(kind: str, features: str | None, python: str, build: Callable[[Path], Path],
           say: Callable[[str], None]) -> tuple[Path, str]:
    """The wheel of ``kind``: kept under its key, else ``build(out_dir)`` made it.

    Returns the wheel's path and how it came: ``reused`` (same key), ``built``
    (kept now) or ``built, not kept`` (the tree has no key). A second process
    asking for the same kind waits for the first and then finds its wheel.
    """
    with locked(f"wheel-{kind}"):
        key, why = wheel_key(kind, features, python)
        if key is not None:
            hit = lookup(kind, key)
            if hit is not None:
                say(f"wheel {kind}: reused {hit.parent.name} (same inputs and profile)")
                return hit, "reused"
        out = cache_root() / "wheels" / kind / (key or "uncached")
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir(parents=True)
        say(f"wheel {kind}: building ({'key ' + key if key else 'no key: ' + '; '.join(why[:3])})")
        wheel = build(out)
        if key is None:
            return wheel, "built, not kept"
        (out / "ok").write_text(key + "\n", encoding="utf-8")
        _keep(kind, key)
        return wheel, "built"


if __name__ == "__main__":
    sys.exit("_gate_build.py is a module of run_upstream_tests.py and gate_prepare.py")
