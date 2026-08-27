# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Two-tier compaction state plus the Tier 1 / Tier 2 implementations — native.

The state, the results and both passes come from the native runtime; the error
class stays Python so a caller can catch it in the usual hierarchy.
"""
from __future__ import annotations

from protocore._native.runtime.context.compaction import (
    _compaction_reference_indices,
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

# The module's own logger. Everything here logs natively; this is the same
# logger under the same name, for a caller that reaches for it to raise or
# lower what this module says.
_logger = get_logger(__name__)


class CompactionExhaustedError(RuntimeError):
    """Compaction failed beyond :attr:`RuntimeConstants.compaction_failed_max_retries`."""


__all__ = [
    "CompactionAttempt",
    "CompactionExhaustedError",
    "CompactionState",
    "Tier1Result",
    "Tier2Result",
    "build_summary_schema",
    "current_tool_batch_protect_index",
    "estimate_message_tokens",
    "run_tier1_truncation",
    "run_tier2_summarisation",
]
