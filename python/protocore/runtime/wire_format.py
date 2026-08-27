# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Compaction wire-format placeholders — native byte-deterministic renderer."""
from __future__ import annotations

import re
from typing import Literal

from protocore._native.runtime.wire_format import (
    PARSE_PATTERN as _PARSE_PATTERN_SOURCE,
    _b64,
    _MARKER,
    _unb64,
    is_compacted_placeholder,
    parse_compacted_placeholder,
    render_compacted_placeholder,
)

# The frame a placeholder is read back out of, compiled on both sides from the
# same text. The parse itself is native; a caller that wants to recognise a
# placeholder in text of its own gets a real compiled pattern.
_PARSE_RE = re.compile(_PARSE_PATTERN_SOURCE)

CompactionVariant = Literal["SNAPSHOT", "RERUN"]

__all__ = [
    "_MARKER",
    "_PARSE_RE",
    "CompactionVariant",
    "_b64",
    "_unb64",
    "is_compacted_placeholder",
    "parse_compacted_placeholder",
    "render_compacted_placeholder",
]
