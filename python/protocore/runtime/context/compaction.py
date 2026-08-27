# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Two-tier compaction state plus the Tier 1 / Tier 2 implementations — native.

The state, the results and both passes come from the native runtime; the error
class stays Python so a caller can catch it in the usual hierarchy.
"""
from __future__ import annotations

import re
from typing import Final

from protocore._native.runtime.context.compaction import (
    INJECTION_PATTERNS as _INJECTION_PATTERN_SOURCES,
    _compaction_reference_indices,
    _compaction_wrapper_floor_tokens,
    _content_is_already_compacted,
    _INJECTION_REPLACEMENT,
    _tool_result_ids,
    _tool_use_ids,
    _wrap_compaction_summary,
    _session_history_seed_indices,
    _tool_name_by_call_id,
    CompactionAttempt,
    CompactionState,
    Tier1Result,
    Tier2Result,
    _block_text_for_estimation,
    _build_summarisation_units,
    _content_preview,
    _effective_eligible_upper,
    _first_user_turn_index,
    _is_compaction_summary,
    _message_text_for_estimation,
    _stable_turn_key,
    _strip_injection_patterns,
    _SummarisationUnit,
    build_summary_schema,
    current_tool_batch_protect_index,
    estimate_message_tokens,
    run_tier1_truncation,
    run_tier2_summarisation,
)
from protocore.logging_utils import get_logger

# What a redaction pass looks for in text that came back from a model,
# compiled on both sides from the same patterns. The redaction itself is
# native; a caller that wants to ask a pattern directly gets a real compiled
# one.
_INJECTION_PATTERNS: Final[tuple[re.Pattern[str], ...]] = tuple(
    re.compile(pattern) for pattern in _INJECTION_PATTERN_SOURCES
)

# The module's own logger. Everything here logs natively; this is the same
# logger under the same name, for a caller that reaches for it to raise or
# lower what this module says.
_logger = get_logger(__name__)


class CompactionExhaustedError(RuntimeError):
    """Compaction failed beyond :attr:`RuntimeConstants.compaction_failed_max_retries`."""


__all__ = [
    "_INJECTION_PATTERNS",
    "_INJECTION_REPLACEMENT",
    "CompactionAttempt",
    "CompactionExhaustedError",
    "CompactionState",
    "Tier1Result",
    "Tier2Result",
    "_SummarisationUnit",
    "_block_text_for_estimation",
    "_build_summarisation_units",
    "_compaction_reference_indices",
    "_compaction_wrapper_floor_tokens",
    "_content_is_already_compacted",
    "_content_preview",
    "_effective_eligible_upper",
    "_first_user_turn_index",
    "_is_compaction_summary",
    "_logger",
    "_message_text_for_estimation",
    "_session_history_seed_indices",
    "_stable_turn_key",
    "_strip_injection_patterns",
    "_tool_name_by_call_id",
    "_tool_result_ids",
    "_tool_use_ids",
    "_wrap_compaction_summary",
    "build_summary_schema",
    "current_tool_batch_protect_index",
    "estimate_message_tokens",
    "run_tier1_truncation",
    "run_tier2_summarisation",
]
