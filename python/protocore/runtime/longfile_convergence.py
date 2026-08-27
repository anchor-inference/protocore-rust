# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Driving a large file to completion when the model will not — native."""
from __future__ import annotations

from typing import Any, Literal

from protocore._native.runtime.longfile_convergence import (
    _active_file_tail,
    _below_expected_floor,
    _BYTE_MUTATION_TOOLS,
    _finalize_floor,
    _int_field,
    _parse_byte_result,
    _plateau_reached,
    _resolve_file_lines,
    _resolve_path_from_args,
    _resolve_write_path,
    _stall_detected,
    _tool_use_block,
    _TURN_ADDED_BYTES_ATTR,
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
from protocore.logging_utils import get_logger

# The module's own logger. Everything here logs natively; this is the same
# logger under the same name, for a caller that reaches for it to raise or
# lower what this module says.
_logger = get_logger(__name__)


class _SafeFormatDict(dict[str, Any]):
    """A ``format_map`` mapping that tolerates a placeholder it does not know.

    The continue message is tenant-overridable, so it can name a placeholder
    that does not exist. Formatting through this renders the unknown name as
    the literal text it was written as — so the typo is visible in the message
    the model receives — and says so once in the log, rather than raising out
    of the driver and ending the run instead of converging it.
    """

    def __missing__(self, key: str) -> str:
        _logger.warning(
            "longfile continue message references unknown placeholder %r; "
            "known keys are path, file_bytes, file_lines, expected_floor_bytes, tail",
            key,
        )
        return "{" + key + "}"

ForcedTool = Literal["AppendFile", "FinalizeFile"]

__all__ = [
    "FINALIZE_FILE_TOOL_NAME",
    "FORCE_NEXT_TOOL_ATTR",
    "_BYTE_MUTATION_TOOLS",
    "_TURN_ADDED_BYTES_ATTR",
    "ForcedTool",
    "_SafeFormatDict",
    "_active_file_tail",
    "_below_expected_floor",
    "_finalize_floor",
    "_int_field",
    "_logger",
    "_parse_byte_result",
    "_plateau_reached",
    "_resolve_file_lines",
    "_resolve_path_from_args",
    "_resolve_write_path",
    "_stall_detected",
    "_tool_use_block",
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
