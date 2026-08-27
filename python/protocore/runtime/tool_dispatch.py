# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``ToolDispatcher`` — the dispatch flow for one tool call, native.

The dispatcher is the single core entry point for executing one
:class:`~protocore.contracts.types.ToolCall` after the model has finished
emitting it: registry lookup, the permission gate, an approval pause, a
timeout-wrapped invocation, the ``PostToolUse`` hook, and the terminal
``tool_result`` envelope.

It never raises on a tool failure — every failure mode arrives as a
:class:`DispatchOutcome` with ``success=False`` and a populated ``error_kind``.
The one exception is a run-level cancel, which is not a failure of the call and
travels as :class:`ToolDispatchCancelled`.

The stream events that belong to the model's own tool-use block are emitted by
the assistant-message stream before this dispatcher runs, and the sandbox's own
cold-start event belongs to the adapter that owns it; neither is synthesised
here.
"""
from __future__ import annotations

import asyncio
import logging
import re
from enum import StrEnum

from protocore._native.runtime.tool_dispatch import (
    DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY,
    DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY,
    DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY,
    DISPATCH_STRUCTURED_ERROR_METADATA_KEY,
    HELPER_RUN_CANCEL_EVENT_KEY,
    HELPER_RUN_WORK_LEDGER_KEY,
    HELPER_SUBAGENT_TREE_BUDGET_KEY,
    HELPER_SUBAGENT_TREE_PERMIT_KEY,
    RUN_SCOPED_HELPER_KEYS,
    STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY,
    STRUCTURED_ERROR_REASON_KEY,
    SUPERVISOR_URL_PATTERN as _SUPERVISOR_URL_PATTERN_SOURCE,
    TOOL_CALL_SOFT_CAP_METADATA_KEY,
    TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY,
    TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY,
    TOOL_CALL_SOFT_CAPS_HELPER_KEY,
    DispatchOutcome,
    ToolDispatcher,
    _annotate_tool_result_event,
    _append_soft_cap_warning_to_content,
    _merge_soft_cap_warning_metadata,
    _record_tool_call_soft_cap_warning,
    clear_run_scoped_helpers,
    consume_sandbox_down_injection_signal,
)
from protocore.runtime.tool_permission import (
    ToolPermissionDecision,
    ToolPermissionOutcome,
)

_logger = logging.getLogger(__name__)

# One pattern, compiled on both sides from the same source: a rotating
# supervisor address is stripped before an error message is hashed, and a
# caller that wants to ask the pattern directly gets a real compiled one.
_SUPERVISOR_URL_PATTERN = re.compile(_SUPERVISOR_URL_PATTERN_SOURCE, re.IGNORECASE)


class DispatchErrorKind(StrEnum):
    """How a dispatch failed.

    Every kind becomes a ``tool_result(success=false)`` block, so the model
    sees the failure and recovers on its next turn. ``consecutive_error_cap``
    is the one the dispatcher writes itself: a real failure is rewritten into
    it once the same call has failed the same way often enough that repeating
    it is no longer worth a turn.
    """

    validation = "validation"
    permission = "permission"
    execution = "execution"
    timeout = "timeout"
    rate_limit = "rate_limit"
    unknown_tool = "unknown_tool"
    consecutive_error_cap = "consecutive_error_cap"


class ToolDispatchCancelled(asyncio.CancelledError):
    """A run-level cancel interrupted an in-flight dispatch.

    A subclass of :class:`asyncio.CancelledError`, so every handler that
    already unwinds on a cancellation treats it identically — while the
    distinct class keeps the origin (a per-run cancel event, not a generic
    task cancellation) readable in a log.
    """


__all__ = [
    "DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY",
    "DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY",
    "DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY",
    "DISPATCH_STRUCTURED_ERROR_METADATA_KEY",
    "HELPER_RUN_CANCEL_EVENT_KEY",
    "HELPER_RUN_WORK_LEDGER_KEY",
    "HELPER_SUBAGENT_TREE_BUDGET_KEY",
    "HELPER_SUBAGENT_TREE_PERMIT_KEY",
    "RUN_SCOPED_HELPER_KEYS",
    "STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY",
    "STRUCTURED_ERROR_REASON_KEY",
    "TOOL_CALL_SOFT_CAPS_HELPER_KEY",
    "TOOL_CALL_SOFT_CAP_METADATA_KEY",
    "TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY",
    "TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY",
    "DispatchErrorKind",
    "DispatchOutcome",
    "ToolDispatchCancelled",
    "ToolDispatcher",
    "ToolPermissionDecision",
    "ToolPermissionOutcome",
    "clear_run_scoped_helpers",
    "consume_sandbox_down_injection_signal",
]
