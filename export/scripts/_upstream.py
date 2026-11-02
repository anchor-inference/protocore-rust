# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Where the upstream core is, and which revision of it this tree translates.

Every export script takes both from ``export/UPSTREAM``: ``commit=`` is the pin
and ``path=`` is the upstream checkout, relative to the repository root. The
environment variable ``PROTOCORE_UPSTREAM`` overrides the path for one run.
"""
from __future__ import annotations

import os
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
UPSTREAM_FILE = REPO_ROOT / "export" / "UPSTREAM"
UPSTREAM_ENV = "PROTOCORE_UPSTREAM"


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
