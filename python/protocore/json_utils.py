# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Defensive JSON parsing — native implementation via protocore._native."""
from __future__ import annotations

from protocore._native.json_utils import (
    JSONNestingDepthExceeded,
    JsonOutputParser,
    OutputParserException,
    PartialJSONParser,
    RobustStreamingJSONParser,
    StreamingJSONParser,
    _coerce_generation_text,
    _json_diff,
    is_strict_json_text,
    parse_complete_json,
    parse_complete_json_any,
    strip_thinking,
    strip_thinking_tokens,
    structured_json_candidates,
    structured_json_strings,
)

__all__ = [
    "JSONNestingDepthExceeded",
    "JsonOutputParser",
    "OutputParserException",
    "PartialJSONParser",
    "RobustStreamingJSONParser",
    "StreamingJSONParser",
    "is_strict_json_text",
    "parse_complete_json",
    "parse_complete_json_any",
    "strip_thinking",
    "strip_thinking_tokens",
    "structured_json_candidates",
    "structured_json_strings",
]
