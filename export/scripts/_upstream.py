# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Where the upstream core is, and which revision of it this tree translates.

Every export script takes both from ``export/UPSTREAM``: ``commit=`` is the pin
and ``path=`` is the upstream checkout, relative to the root of the main
checkout of this repository - the directory that holds the repository's
``.git`` (``git rev-parse --git-common-dir``) - so a linked worktree of this
repository, wherever it is parked, finds the same upstream checkout as the
main one. The environment variable ``PROTOCORE_UPSTREAM`` overrides the path
for one run; a path that is not a git checkout is refused with both names.

``export/pinned/`` of the working tree holds the pinned checkout;
``PROTOCORE_PINNED_DIR`` puts it elsewhere, so several worktrees can share
one checkout of the pin (it is only read, and checked before every use).

Nothing reads the checkout's working tree. Whatever the checkout has checked
out, :func:`pinned_tree` makes ``export/pinned/<sha>/`` (ignored by git) a git
worktree of the upstream repository, detached at the pinned commit, and the
scripts read that tree, so a generator's ``--check`` and the test gate answer
for the pin and nothing else. It is a checkout and not an archive because two
upstream tests read ``git ls-files``. The tree is not trusted for having been
made: every time it is handed out it is checked to be at the commit with no
tracked file modified, no untracked file, and no ignored file besides the ones
the gate itself puts there (:data:`ALLOWED_IGNORED`); a tree that differs is
named and checked out again. ``PROTOCORE_UPSTREAM_REV`` names another revision
for one run, which is how a replay step checks the commit it is about to absorb.

Git is asked with ``GIT_NO_REPLACE_OBJECTS=1``, so a ``git replace`` in the
checkout cannot stand another tree in for the pinned one. A ``__pycache__`` in
the tree is a difference — a stale ``.pyc`` is loaded in place of its source —
and so that reading the tree does not write one, every script that imports
this module runs without writing bytecode.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
UPSTREAM_FILE = REPO_ROOT / "export" / "UPSTREAM"
UPSTREAM_ENV = "PROTOCORE_UPSTREAM"
REV_ENV = "PROTOCORE_UPSTREAM_REV"
PINNED_ENV = "PROTOCORE_PINNED_DIR"
PINNED_DIR = (
    Path(os.environ[PINNED_ENV]).expanduser().resolve()
    if os.environ.get(PINNED_ENV)
    else REPO_ROOT / "export" / "pinned"
)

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


def main_checkout_root() -> Path:
    """The root of the main checkout of this repository.

    In a linked worktree that is not the working tree itself: it is the
    directory that holds the repository's common ``.git``. Outside git (an
    unpacked archive) it is the working tree.
    """
    try:
        common = subprocess.check_output(
            ["git", "-C", str(REPO_ROOT), "rev-parse", "--path-format=absolute", "--git-common-dir"],
            text=True,
            stderr=subprocess.DEVNULL,
            env=_git_env(),
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return REPO_ROOT
    common_dir = Path(common)
    return common_dir.parent if common_dir.name == ".git" else REPO_ROOT


def upstream_checkout() -> Path:
    """The upstream git checkout named by ``path=`` (or the override).

    Refuses, naming what it tried, a directory that is not a git checkout.
    """
    override = os.environ.get(UPSTREAM_ENV)
    if override:
        found = Path(override).expanduser().resolve()
        source = f"{UPSTREAM_ENV}={override}"
    else:
        path = read_upstream()["path"]
        found = (main_checkout_root() / path).resolve()
        source = f"path={path} of {UPSTREAM_FILE.relative_to(REPO_ROOT)}, relative to {main_checkout_root()}"
    if not (found / ".git").exists():
        raise SystemExit(
            f"the upstream checkout {found} ({source}) is not a git checkout; "
            f"set {UPSTREAM_ENV} to a checkout of the upstream core"
        )
    return found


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
    return _git("rev-parse", "--verify", "--quiet", f"{wanted}^{{commit}}")


# Ignored files the gate itself puts into the pinned tree: the reference
# environment is synced from a lock the upstream repository does not track.
ALLOWED_IGNORED = frozenset({"uv.lock"})


def _tree_git(tree: Path, *args: str) -> str:
    return subprocess.check_output(
        ["git", "-C", str(tree), *args], text=True, stderr=subprocess.PIPE, env=_git_env()
    )


def tree_differences(dest: Path, sha: str) -> list[str]:
    """How the checkout at ``dest`` differs from the tree of ``sha``.

    A difference is a HEAD other than ``sha``, a modified, deleted or
    untracked file, or an ignored file outside :data:`ALLOWED_IGNORED` (a
    ``__pycache__`` or ``.pytest_cache`` included). Empty means ``dest`` is
    that tree.
    """
    if not (dest / ".git").exists():
        return [f"{dest} is not a git checkout"]
    try:
        head = _tree_git(dest, "rev-parse", "HEAD").strip()
        status = _tree_git(
            dest, "status", "--porcelain=v1", "-z", "--ignored=matching", "--untracked-files=all"
        )
    except (OSError, subprocess.CalledProcessError) as exc:
        return [f"git cannot read {dest}: {exc}"]
    found: list[str] = []
    if head != sha:
        found.append(f"HEAD is {head[:12]}, not {sha[:12]}")
    for record in status.split("\0"):
        if not record:
            continue
        code, path = record[:2], record[3:]
        if code == "!!":
            if path.rstrip("/") in ALLOWED_IGNORED:
                continue
            found.append(f"ignored {path}")
        elif code == "??":
            found.append(f"added {path}")
        else:
            found.append(f"modified {path} ({code.strip()})")
    return found


def _checkout(sha: str, dest: Path) -> None:
    """``dest`` becomes a detached worktree of the upstream repository at ``sha``."""
    PINNED_DIR.mkdir(parents=True, exist_ok=True)
    if dest.exists():
        if (dest / ".git").is_file():
            _git("worktree", "remove", "--force", str(dest))
        else:
            shutil.rmtree(dest)
    _git("worktree", "prune")
    _git("worktree", "add", "--detach", "--force", str(dest), sha)
    print(f"upstream tree {sha[:12]} checked out at {dest}", file=sys.stderr)


def pinned_tree(rev: str | None = None) -> Path:
    """A git checkout of the upstream tree at ``rev`` (default: the pin).

    An existing checkout is reused only when it is exactly the commit's tree;
    otherwise what differs is printed and the tree is checked out again.
    """
    sha = resolve_rev(rev)
    dest = PINNED_DIR / sha
    if dest.exists():
        differences = tree_differences(dest, sha)
        if not differences:
            return dest
        print(
            f"the checkout of {sha[:12]} differs from the commit "
            f"({len(differences)} entries); checking it out again:",
            file=sys.stderr,
        )
        for line in differences[:20]:
            print(f"  {line}", file=sys.stderr)
    _checkout(sha, dest)
    differences = tree_differences(dest, sha)
    if differences:
        raise SystemExit(
            f"a fresh checkout of {sha[:12]} does not match the commit: "
            + "; ".join(differences[:5])
        )
    return dest


def tree_commit(tree: Path) -> str:
    """The commit a tree passed to a script stands for, refusing a moving one.

    The tree has to be a git checkout whose HEAD is the pin and that differs
    from the commit in nothing (see :func:`tree_differences`); otherwise what
    a script reads from it is not the pin.
    """
    expected = resolve_rev()
    differences = tree_differences(tree, expected)
    if differences:
        raise SystemExit(f"{tree} is not the tree of the pin {expected[:12]}: " + "; ".join(differences[:5]))
    return expected
