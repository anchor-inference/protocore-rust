# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Persistent, structured cross-run session memory — native."""
from __future__ import annotations

from protocore._native.runtime.context.session_memory import (
    _arg_by_keys,
    _cap_running_summary,
    _CONTENT_ARG_KEYS,
    _CONTENT_SNAPSHOT_MAX_CHARS,
    _FILE_WRITE_TOOLS,
    _is_file_write_tool,
    _ledger_message,
    _MAX_FILES,
    _message_tokens,
    _parse_args,
    _PATH_ARG_KEYS,
    _serialize_message,
    _serialize_turns,
    _SERIALIZE_TOOL_ARGS_MAX_CHARS,
    _SERIALIZE_TOOL_RESULT_MAX_CHARS,
    _summary_message,
    _tag_seeded,
    _tag_seeded_reference,
    _tail_by_budget,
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
