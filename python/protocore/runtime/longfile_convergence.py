# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Driving a large file to completion when the model will not — native."""
from __future__ import annotations

from typing import Literal

from protocore._native.runtime.longfile_convergence import (
    _active_file_tail,
    FINALIZE_FILE_TOOL_NAME,
    FORCE_NEXT_TOOL_ATTR,
    active_file_bytes,
    active_path_truncation_seen,
    append_breaker_tripped,
    build_continue_message,
    commit_forced_append,
    commit_forced_finalize,
    decide_next_forced_tool,
    finalize_permitted,
    is_enabled,
    note_truncated_mutation,
    observe_tool_result,
    peek_force_next_tool,
    plausibly_complete,
    register_completed_turn,
    register_turn_byte_production,
    set_force_next_tool,
    take_force_next_tool,
    terminal_seal_required,
)

ForcedTool = Literal["AppendFile", "FinalizeFile"]

__all__ = [
    "FINALIZE_FILE_TOOL_NAME",
    "FORCE_NEXT_TOOL_ATTR",
    "ForcedTool",
    "active_file_bytes",
    "active_path_truncation_seen",
    "append_breaker_tripped",
    "build_continue_message",
    "commit_forced_append",
    "commit_forced_finalize",
    "decide_next_forced_tool",
    "finalize_permitted",
    "is_enabled",
    "note_truncated_mutation",
    "observe_tool_result",
    "peek_force_next_tool",
    "plausibly_complete",
    "register_completed_turn",
    "register_turn_byte_production",
    "set_force_next_tool",
    "take_force_next_tool",
    "terminal_seal_required",
]
