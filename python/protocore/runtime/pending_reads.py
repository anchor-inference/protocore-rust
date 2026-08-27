# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Forced read-back of the files a tool result declares — native."""
from __future__ import annotations

from protocore._native.runtime.pending_reads import (
    FORCED_TOOL_NAME,
    _abandoned,
    _already_read,
    _attempts_exhausted,
    _declared_paths,
    _normalise,
    _record_declarations,
    _record_read,
    _resolve_path_from_args,
    _same_file,
    charge_forced_attempt,
    is_enabled,
    note_not_forced,
    observe_tool_result,
    peek_forced_tool,
    pending_paths,
    release_exhausted,
)
from protocore.logging_utils import get_logger

# The module's own logger. Everything here logs natively; this is the same
# logger under the same name, for a caller that reaches for it to raise or
# lower what this module says.
_logger = get_logger(__name__)

__all__ = [
    "FORCED_TOOL_NAME",
    "_abandoned",
    "_already_read",
    "_attempts_exhausted",
    "_declared_paths",
    "_logger",
    "_normalise",
    "_record_declarations",
    "_record_read",
    "_resolve_path_from_args",
    "_same_file",
    "charge_forced_attempt",
    "is_enabled",
    "note_not_forced",
    "observe_tool_result",
    "peek_forced_tool",
    "pending_paths",
    "release_exhausted",
]
