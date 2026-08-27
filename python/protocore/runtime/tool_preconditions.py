# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Tool dependency graph with preconditions — native."""
from __future__ import annotations

import logging

import re

from protocore._native.runtime.tool_preconditions import (
    PARAM_PATTERN as _PARAM_PATTERN_SOURCE,
    SATISFIED_PRECONDITIONS_KEY,
    _DEFAULT_PATH_FIELDS,
    _PRECONDITION_PATH_FIELDS_BY_TOOL_SUFFIX as _PATH_FIELDS_BY_SUFFIX_PAIRS,
    _is_precondition_satisfied,
    _normalize_path,
    _satisfaction_path_fields,
    check_preconditions,
    compute_masked_tools,
    derive_satisfied_from_messages,
    load_satisfied_set,
    record_satisfaction,
    resolve_precondition,
    store_satisfied_set,
)

# The placeholder a precondition pattern names an argument with, compiled on
# both sides from the same text.
_PARAM_RE = re.compile(_PARAM_PATTERN_SOURCE)

# Tool-name suffixes whose satisfaction is proved only by where they wrote.
_PRECONDITION_PATH_FIELDS_BY_TOOL_SUFFIX: dict[str, tuple[str, ...]] = dict(
    _PATH_FIELDS_BY_SUFFIX_PAIRS
)

logger = logging.getLogger(__name__)

__all__ = [
    "SATISFIED_PRECONDITIONS_KEY",
    "_DEFAULT_PATH_FIELDS",
    "_PARAM_RE",
    "_PRECONDITION_PATH_FIELDS_BY_TOOL_SUFFIX",
    "_is_precondition_satisfied",
    "_normalize_path",
    "_satisfaction_path_fields",
    "check_preconditions",
    "compute_masked_tools",
    "derive_satisfied_from_messages",
    "load_satisfied_set",
    "logger",
    "record_satisfaction",
    "resolve_precondition",
    "store_satisfied_set",
]
