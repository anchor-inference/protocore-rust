# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Persistent, structured cross-run session memory — native."""
from __future__ import annotations

from protocore._native.runtime.context.session_memory import (
    END_OF_SUMMARY_MARKER,
    SUMMARY_SYSTEM,
    ArtifactLedger,
    FoldResult,
    SessionMemory,
    bound_catchup_source,
    build_seed,
    build_summary_user_message,
    estimate_messages_tokens,
    extract_artifacts,
    fold_run,
    render_ledger,
    running_summary_needed,
    summary_fold_threshold_tokens,
)

__all__ = [
    "END_OF_SUMMARY_MARKER",
    "SUMMARY_SYSTEM",
    "ArtifactLedger",
    "FoldResult",
    "SessionMemory",
    "bound_catchup_source",
    "build_seed",
    "build_summary_user_message",
    "estimate_messages_tokens",
    "extract_artifacts",
    "fold_run",
    "render_ledger",
    "running_summary_needed",
    "summary_fold_threshold_tokens",
]
