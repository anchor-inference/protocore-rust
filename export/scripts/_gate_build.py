#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the gate keeps between runs, and the lock that makes one process wait for another.

``cache_root`` is where results are kept (``PROTOCORE_GATE_CACHE``, else
``target/gate/cache``); ``locked`` is an exclusive ``flock`` on a file there, so
a process that asks for what another is making waits for it and then finds it.
"""
from __future__ import annotations

import fcntl
import os
import sys
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]


def cache_root() -> Path:
    """Where results are kept: ``PROTOCORE_GATE_CACHE``, else ``target/gate/cache``."""
    env = os.environ.get("PROTOCORE_GATE_CACHE")
    root = Path(env).expanduser().resolve() if env else _target_dir() / "gate" / "cache"
    root.mkdir(parents=True, exist_ok=True)
    return root


def _target_dir() -> Path:
    env = os.environ.get("CARGO_TARGET_DIR")
    return Path(env).expanduser().resolve() if env else REPO_ROOT / "target"


@contextmanager
def locked(name: str) -> Iterator[None]:
    """An exclusive ``flock`` on ``<cache>/<name>.lock``, held until the block ends."""
    with (cache_root() / f"{name}.lock").open("a+") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(handle, fcntl.LOCK_UN)


if __name__ == "__main__":
    sys.exit("_gate_build.py is a module of run_upstream_tests.py")
