# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Multilingual token-counting heuristic — native."""
from __future__ import annotations

from enum import StrEnum

from protocore._native.runtime.token_counting import (
    chars_per_token,
    detect_profile,
    estimate_tokens,
)


class LanguageProfile(StrEnum):
    """Per-text language profile for the chars-per-token heuristic."""

    latin_prose = "latin_prose"
    cyrillic_prose = "cyrillic_prose"
    cyrillic_in_json_escape = "cyrillic_in_json_escape"
    cjk = "cjk"
    json_struct = "json_struct"


__all__ = [
    "LanguageProfile",
    "chars_per_token",
    "detect_profile",
    "estimate_tokens",
]
