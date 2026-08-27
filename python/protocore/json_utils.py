# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Defensive JSON parsing — native implementation via protocore._native."""
from __future__ import annotations

import re
from typing import Final

from protocore._native.json_utils import (
    JSON_FENCE_PATTERN as _JSON_FENCE_PATTERN_SOURCE,
    THINK_TAG_PATTERN as _THINK_TAG_PATTERN_SOURCE,
    THINK_TAG_UNCLOSED_PATTERN as _THINK_TAG_UNCLOSED_PATTERN_SOURCE,
    JSONNestingDepthExceeded,
    JsonOutputParser,
    OutputParserException,
    PartialJSONParser,
    RobustStreamingJSONParser,
    StreamingJSONParser,
    _coerce_generation_text,
    _escape_json_pointer_token,
    _exceeds_nesting_depth,
    _extract_json_slice,
    _json_diff,
    _parse_any,
    _reject_deep_nesting,
    is_strict_json_text,
    parse_complete_json,
    parse_complete_json_any,
    strip_thinking,
    strip_thinking_tokens,
    structured_json_candidates,
    structured_json_strings,
)

# The spans a model's own thinking arrives in, and the fence it wraps a
# document in, compiled on both sides from the same text. The stripping itself
# is native; a caller that wants to ask a pattern directly gets a real
# compiled one.
_THINK_TAG_RE: Final[re.Pattern[str]] = re.compile(
    _THINK_TAG_PATTERN_SOURCE, re.IGNORECASE
)
_THINK_TAG_UNCLOSED_RE: Final[re.Pattern[str]] = re.compile(
    _THINK_TAG_UNCLOSED_PATTERN_SOURCE, re.IGNORECASE
)
_JSON_FENCE_RE: Final[re.Pattern[str]] = re.compile(
    _JSON_FENCE_PATTERN_SOURCE, re.IGNORECASE
)

# The prefix a model writes before its answer. This one is stated here rather
# than read from the native side: it is written with a lookahead, which the
# engine the runtime matches with does not have, so the runtime recognises the
# same prefix by scanning for it instead.
_THINKING_PROCESS_PREFIX_RE: Final[re.Pattern[str]] = re.compile(
    r"^\s*Thinking Process:[\s\S]*?\n\s*\n(?=[\[{])",
    re.IGNORECASE,
)

__all__ = [
    "_JSON_FENCE_RE",
    "_THINKING_PROCESS_PREFIX_RE",
    "_THINK_TAG_RE",
    "_THINK_TAG_UNCLOSED_RE",
    "JSONNestingDepthExceeded",
    "JsonOutputParser",
    "OutputParserException",
    "PartialJSONParser",
    "RobustStreamingJSONParser",
    "StreamingJSONParser",
    "_coerce_generation_text",
    "_escape_json_pointer_token",
    "_exceeds_nesting_depth",
    "_extract_json_slice",
    "_json_diff",
    "_parse_any",
    "_reject_deep_nesting",
    "is_strict_json_text",
    "parse_complete_json",
    "parse_complete_json_any",
    "strip_thinking",
    "strip_thinking_tokens",
    "structured_json_candidates",
    "structured_json_strings",
]
