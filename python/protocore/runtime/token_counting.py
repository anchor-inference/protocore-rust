# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Multilingual token-counting heuristic — native."""
from __future__ import annotations

from enum import StrEnum

import re

from protocore._native.runtime.token_counting import (
    CJK_PATTERN as _CJK_PATTERN_SOURCE,
    CYRILLIC_JSON_ESCAPE_PATTERN as _CYRILLIC_JSON_ESCAPE_PATTERN_SOURCE,
    CYRILLIC_PATTERN as _CYRILLIC_PATTERN_SOURCE,
    JSON_STRUCT_CHARS as _JSON_STRUCT_CHARS_SOURCE,
    chars_per_token,
    detect_profile,
    estimate_tokens,
)

# What the estimator costs separately, each stated once and read from the same
# source on both sides. The counting itself is native; a caller that wants to
# ask a class directly — is this passage Cyrillic? — gets a real compiled one.
_CYRILLIC_JSON_ESCAPE_RE = re.compile(_CYRILLIC_JSON_ESCAPE_PATTERN_SOURCE)
_CYRILLIC_RE = re.compile(_CYRILLIC_PATTERN_SOURCE)
_CJK_RE = re.compile(_CJK_PATTERN_SOURCE)
_JSON_STRUCT_CHARS = frozenset(_JSON_STRUCT_CHARS_SOURCE)


class LanguageProfile(StrEnum):
    """Per-text language profile for the chars-per-token heuristic."""

    latin_prose = "latin_prose"
    cyrillic_prose = "cyrillic_prose"
    cyrillic_in_json_escape = "cyrillic_in_json_escape"
    cjk = "cjk"
    json_struct = "json_struct"


__all__ = [
    "_CJK_RE",
    "_CYRILLIC_JSON_ESCAPE_RE",
    "_CYRILLIC_RE",
    "_JSON_STRUCT_CHARS",
    "LanguageProfile",
    "chars_per_token",
    "detect_profile",
    "estimate_tokens",
]
