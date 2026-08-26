# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Protocore — Rust translation (native core + Python facade).

This package is **not** a drop-in replacement yet. The import name is
already ``protocore`` so hosts will not have to change it; the public
surface is filled in as community files are exported. The intended
runtime is a GIL-free native loop (``docs/native.md``). See
``docs/substitution.md`` before installing this over the community
wheel.
"""
from __future__ import annotations

__version__ = "2.0.0a3"
__upstream_commit__ = "c326b1a7ad6eab880a37e98d4d48a8ba9fba52d4"

__all__ = ["__version__", "__upstream_commit__"]
