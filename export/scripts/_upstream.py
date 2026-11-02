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
The copy is not trusted for having been made: every time it is handed out its
files are hashed and compared with the commit's tree, and a copy that differs
(an edited, added or removed file) is named and exported again.
``PROTOCORE_UPSTREAM_REV`` names another revision for one run, which is how a
replay step checks the commit it is about to absorb.

Git is asked with ``GIT_NO_REPLACE_OBJECTS=1``, so a ``git replace`` in the
checkout cannot stand another tree in for the pinned one. Nothing in the
export is exempt from the comparison — a ``__pycache__`` there is an added
file, since a stale ``.pyc`` is loaded in place of its source — and so that
reading the export does not write one, every script that imports this module
runs without writing bytecode.
"""
from __future__ import annotations

import hashlib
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

# Importing the exported sources must not leave bytecode beside them: the
# export is compared file by file with the commit, and a .pyc is not in it.
sys.dont_write_bytecode = True


def _git_env() -> dict[str, str]:
    """The environment every git call here runs in: replacements ignored."""
    return {**os.environ, "GIT_NO_REPLACE_OBJECTS": "1"}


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
            ["git", "-C", str(checkout), *args],
            text=True,
            stderr=subprocess.PIPE,
            env=_git_env(),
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


def _tree_listing(sha: str) -> dict[str, tuple[str, str]]:
    """Every path ``git archive`` writes for ``sha``: its mode and blob id."""
    out = _git("ls-tree", "-r", "-z", "--full-tree", sha)
    listing: dict[str, tuple[str, str]] = {}
    for record in out.split("\0"):
        if not record:
            continue
        meta, _, path = record.partition("\t")
        mode, kind, blob = meta.split()
        if kind == "blob":
            listing[path] = (mode, blob)
    return listing


def _blob_id(data: bytes) -> str:
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def tree_differences(dest: Path, sha: str) -> list[str]:
    """How the files under ``dest`` differ from the tree of ``sha``.

    Each file is hashed the way git hashes a blob and compared with the blob
    the commit names for that path; a symlink is compared by its target. A
    file the commit does not have is a difference, except the marker — a
    ``__pycache__`` or ``.pytest_cache`` included. Empty means ``dest`` is
    that tree.
    """
    expected = _tree_listing(sha)
    found: list[str] = []
    seen: set[str] = set()
    for root, dirs, files in os.walk(dest):
        root_path = Path(root)
        names = list(files)
        for name in list(dirs):
            if (root_path / name).is_symlink():
                names.append(name)
        for name in names:
            path = root_path / name
            rel = path.relative_to(dest).as_posix()
            if rel == MARKER:
                continue
            seen.add(rel)
            wanted = expected.get(rel)
            if wanted is None:
                found.append(f"added {rel}")
                continue
            mode, blob = wanted
            if mode == "120000":
                data = os.readlink(path).encode() if path.is_symlink() else None
            else:
                data = None if path.is_symlink() else path.read_bytes()
            if data is None or _blob_id(data) != blob:
                found.append(f"modified {rel}")
    found.extend(f"removed {rel}" for rel in sorted(set(expected) - seen))
    return found


def _export(sha: str, dest: Path) -> None:
    partial = PINNED_DIR / f".{sha}.partial"
    shutil.rmtree(partial, ignore_errors=True)
    partial.mkdir(parents=True)
    proc = subprocess.Popen(
        ["git", "-C", str(upstream_checkout()), "archive", "--format=tar", sha],
        stdout=subprocess.PIPE,
        env=_git_env(),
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


def pinned_tree(rev: str | None = None) -> Path:
    """A read-only export of the upstream tree at ``rev`` (default: the pin).

    An existing export is reused only when its files are the commit's tree;
    otherwise what differs is printed and the tree is exported again.
    """
    sha = resolve_rev(rev)
    dest = PINNED_DIR / sha
    marker = dest / MARKER
    if marker.is_file() and marker.read_text(encoding="utf-8").strip() == sha:
        differences = tree_differences(dest, sha)
        if not differences:
            return dest
        print(
            f"the export of {sha[:12]} differs from the commit "
            f"({len(differences)} files); exporting it again:",
            file=sys.stderr,
        )
        for line in differences[:20]:
            print(f"  {line}", file=sys.stderr)
    _export(sha, dest)
    differences = tree_differences(dest, sha)
    if differences:
        raise SystemExit(
            f"a fresh export of {sha[:12]} does not match the commit's tree: "
            + "; ".join(differences[:5])
        )
    return dest


def tree_commit(tree: Path) -> str:
    """The commit a tree passed to a script stands for, refusing a moving one.

    An export made by :func:`pinned_tree` carries its sha. Any other directory
    has to be a git checkout whose HEAD is the pin and whose tracked files are
    unmodified; otherwise what a script reads from it is not the pin.
    """
    marker = tree / MARKER
    if marker.is_file():
        sha = marker.read_text(encoding="utf-8").strip()
        differences = tree_differences(tree, sha)
        if differences:
            raise SystemExit(
                f"{tree} is not the tree of {sha[:12]}: " + "; ".join(differences[:5])
            )
        return sha
    try:
        head = subprocess.check_output(
            ["git", "-C", str(tree), "rev-parse", "HEAD"], text=True, env=_git_env()
        ).strip()
        dirty = subprocess.check_output(
            ["git", "-C", str(tree), "status", "--porcelain", "--untracked-files=no"],
            text=True,
            env=_git_env(),
        ).strip()
    except (OSError, subprocess.CalledProcessError) as exc:
        raise SystemExit(f"{tree} is neither a pinned export nor a git checkout") from exc
    expected = resolve_rev()
    if head != expected:
        raise SystemExit(f"{tree} is at {head[:12]}, not at the pin {expected[:12]}")
    if dirty:
        raise SystemExit(f"{tree} has modified tracked files; it is not the pin")
    return head
