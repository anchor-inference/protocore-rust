# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Compaction wire-format placeholders — native byte-deterministic renderer."""
from __future__ import annotations

from typing import Literal

from protocore._native.runtime.wire_format import (
    is_compacted_placeholder,
    parse_compacted_placeholder,
    render_compacted_placeholder,
)

CompactionVariant = Literal["SNAPSHOT", "RERUN"]

__all__ = [
    "CompactionVariant",
    "is_compacted_placeholder",
    "parse_compacted_placeholder",
    "render_compacted_placeholder",
]
