# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Evict unmarked results of read-shaped tools from the next request — native."""
from __future__ import annotations

from protocore._native.runtime.result_eviction import (
    EVICTABLE_TOOLS,
    apply_line_cap,
    evict_history_for_llm,
    is_compacted_placeholder,
    is_pinned_result,
    tool_name_for_result,
)

__all__ = [
    "EVICTABLE_TOOLS",
    "apply_line_cap",
    "evict_history_for_llm",
    "is_compacted_placeholder",
    "is_pinned_result",
    "tool_name_for_result",
]
