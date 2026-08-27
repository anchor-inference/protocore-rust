# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Tool dependency graph with preconditions — native."""
from __future__ import annotations

import logging

from protocore._native.runtime.tool_preconditions import (
    SATISFIED_PRECONDITIONS_KEY,
    check_preconditions,
    compute_masked_tools,
    derive_satisfied_from_messages,
    load_satisfied_set,
    record_satisfaction,
    resolve_precondition,
    store_satisfied_set,
)

logger = logging.getLogger(__name__)

__all__ = [
    "SATISFIED_PRECONDITIONS_KEY",
    "check_preconditions",
    "compute_masked_tools",
    "derive_satisfied_from_messages",
    "load_satisfied_set",
    "record_satisfaction",
    "resolve_precondition",
    "store_satisfied_set",
]
