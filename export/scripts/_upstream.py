# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Where the upstream core is, and which revision of it this tree translates.

Every export script takes both from ``export/UPSTREAM``: ``commit=`` is the pin
and ``path=`` is the upstream checkout, relative to the repository root. The
environment variable ``PROTOCORE_UPSTREAM`` overrides the path for one run.

Nothing reads the checkout's working tree. Whatever the checkout has checked
out, :func:`pinned_tree` exports the pinned commit with ``git archive`` into
``export/pinned/<sha>/`` (ignored by git) and the scripts read that copy, so a
generator's ``--check`` and the test gate answer for the pin and nothing else.
``PROTOCORE_UPSTREAM_REV`` names another revision for one run, which is how a
replay step checks the commit it is about to absorb.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
UPSTREAM_FILE = REPO_ROOT / "export" / "UPSTREAM"
UPSTREAM_ENV = "PROTOCORE_UPSTREAM"
REV_ENV = "PROTOCORE_UPSTREAM_REV"
PINNED_DIR = REPO_ROOT / "export" / "pinned"
MARKER = ".pinned-commit"


def read_upstream() -> dict[str, str]:
    """The ``key=value`` fields of ``export/UPSTREAM``."""
    fields: dict[str, str] = {}
    for raw in UPSTREAM_FILE.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, _, value = line.partition("=")
        fields[key.strip()] = value.strip()
    for key in ("commit", "path"):
        if not fields.get(key):
            raise SystemExit(f"no {key}= in {UPSTREAM_FILE}")
    return fields


def pin() -> str:
    """The full upstream commit this tree translates."""
    return read_upstream()["commit"]


def upstream_checkout() -> Path:
    """The upstream git checkout named by ``path=`` (or the override)."""
    override = os.environ.get(UPSTREAM_ENV)
    if override:
        return Path(override).expanduser().resolve()
    return (REPO_ROOT / read_upstream()["path"]).resolve()


def _git(*args: str) -> str:
    checkout = upstream_checkout()
    try:
        return subprocess.check_output(
            ["git", "-C", str(checkout), *args], text=True, stderr=subprocess.PIPE
        ).strip()
    except FileNotFoundError as exc:
        raise SystemExit(f"git is not available: {exc}") from exc
    except subprocess.CalledProcessError as exc:
        raise SystemExit(
            f"git {' '.join(args)} failed in the upstream checkout {checkout}: "
            f"{exc.stderr.strip()}"
        ) from exc


def resolve_rev(rev: str | None = None) -> str:
    """The full sha of ``rev`` (default: the override, else the pin)."""
    wanted = rev or os.environ.get(REV_ENV) or pin()
    if not upstream_checkout().is_dir():
        raise SystemExit(
            f"upstream checkout {upstream_checkout()} does not exist; set path= in "
            f"{UPSTREAM_FILE} or {UPSTREAM_ENV}"
        )
    return _git("rev-parse", "--verify", "--quiet", f"{wanted}^{{commit}}")


def pinned_tree(rev: str | None = None) -> Path:
    """A read-only export of the upstream tree at ``rev`` (default: the pin)."""
    sha = resolve_rev(rev)
    dest = PINNED_DIR / sha
    marker = dest / MARKER
    if marker.is_file() and marker.read_text(encoding="utf-8").strip() == sha:
        return dest
    partial = PINNED_DIR / f".{sha}.partial"
    shutil.rmtree(partial, ignore_errors=True)
    partial.mkdir(parents=True)
    proc = subprocess.Popen(
        ["git", "-C", str(upstream_checkout()), "archive", "--format=tar", sha],
        stdout=subprocess.PIPE,
    )
    assert proc.stdout is not None
    with tarfile.open(fileobj=proc.stdout, mode="r|") as archive:
        archive.extractall(partial, filter="data")
    if proc.wait() != 0:
        shutil.rmtree(partial, ignore_errors=True)
        raise SystemExit(f"git archive {sha} failed in {upstream_checkout()}")
    (partial / MARKER).write_text(sha + "\n", encoding="utf-8")
    shutil.rmtree(dest, ignore_errors=True)
    partial.rename(dest)
    print(f"upstream tree {sha[:12]} exported to {dest}", file=sys.stderr)
    return dest


def tree_commit(tree: Path) -> str:
    """The commit a tree passed to a script stands for, refusing a moving one.

    An export made by :func:`pinned_tree` carries its sha. Any other directory
    has to be a git checkout whose HEAD is the pin and whose tracked files are
    unmodified; otherwise what a script reads from it is not the pin.
    """
    marker = tree / MARKER
    if marker.is_file():
        return marker.read_text(encoding="utf-8").strip()
    try:
        head = subprocess.check_output(
            ["git", "-C", str(tree), "rev-parse", "HEAD"], text=True
        ).strip()
        dirty = subprocess.check_output(
            ["git", "-C", str(tree), "status", "--porcelain", "--untracked-files=no"],
            text=True,
        ).strip()
    except (OSError, subprocess.CalledProcessError) as exc:
        raise SystemExit(f"{tree} is neither a pinned export nor a git checkout") from exc
    expected = resolve_rev()
    if head != expected:
        raise SystemExit(f"{tree} is at {head[:12]}, not at the pin {expected[:12]}")
    if dirty:
        raise SystemExit(f"{tree} has modified tracked files; it is not the pin")
    return head
