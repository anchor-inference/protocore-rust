# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Evidence-ref canonicalization — native RFC-3986 projection."""
from __future__ import annotations

from typing import Final

import re

from protocore._native.contracts.references import (
    PERCENT_ESCAPE_PATTERN as _PERCENT_ESCAPE_PATTERN_SOURCE,
    SUBLOCATOR_RE,
    _decode_unreserved_escape,
    _percent_decode_unreserved,
    _QUOTE_CHARS,
    _remove_dot_segments,
    _strip_enclosing_quotes,
    _strip_final_extension,
    _UNRESERVED,
    normalize_ref,
)

# A percent escape, compiled on both sides from the same text.
_PERCENT_ESCAPE_RE: Final[re.Pattern[str]] = re.compile(_PERCENT_ESCAPE_PATTERN_SOURCE)

__all__ = [
    "SUBLOCATOR_RE",
    "_PERCENT_ESCAPE_RE",
    "_QUOTE_CHARS",
    "_UNRESERVED",
    "_decode_unreserved_escape",
    "_percent_decode_unreserved",
    "_remove_dot_segments",
    "_strip_enclosing_quotes",
    "_strip_final_extension",
    "normalize_ref",
]
