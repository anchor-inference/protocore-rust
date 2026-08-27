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
import contextlib
import logging
import re
from enum import StrEnum
from typing import Any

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
    BASH_CMD_MISSING_PATTERN as _BASH_CMD_MISSING_PATTERN_SOURCE,
    CONTRACT_HALLUCINATION_PATTERN as _CONTRACT_HALLUCINATION_PATTERN_SOURCE,
    FILE_PATH_PATTERN as _FILE_PATH_PATTERN_SOURCE,
    HEX_TOKEN_PATTERN as _HEX_TOKEN_PATTERN_SOURCE,
    NUMBER_PATTERN as _NUMBER_PATTERN_SOURCE,
    QUOTED_PATTERN as _QUOTED_PATTERN_SOURCE,
    SANDBOX_DOWN_PATTERN as _SANDBOX_DOWN_PATTERN_SOURCE,
    STRING_TYPE_VALIDATION_PATTERN as _STRING_TYPE_VALIDATION_PATTERN_SOURCE,
    SUPERVISOR_URL_PATTERN as _SUPERVISOR_URL_PATTERN_SOURCE,
    TIMEOUT_DURATION_PATTERN as _TIMEOUT_DURATION_PATTERN_SOURCE,
    UUID_PATTERN as _UUID_PATTERN_SOURCE,
    TOOL_CALL_SOFT_CAP_METADATA_KEY,
    TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY,
    TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY,
    TOOL_CALL_SOFT_CAPS_HELPER_KEY,
    DispatchOutcome,
    ToolDispatcher,
    _CONSECUTIVE_ERROR_STATE_KEY,
    _DEFAULT_CONSECUTIVE_ERROR_CAP,
    _DEFAULT_SANDBOX_DOWN_THRESHOLD,
    _DEFAULT_STRING_TYPE_TERMINAL_CAP,
    _SANDBOX_DOWN_CANONICAL_SUFFIX,
    _SANDBOX_DOWN_INJECTION_PENDING_KEY,
    _SANDBOX_DOWN_STREAK_STATE_KEY,
    _STRING_TYPE_CANONICAL_MARKER,
    _STRING_TYPE_STREAK_STATE_KEY,
    _TOOL_CALL_SOFT_CAP_COUNTS_KEY,
    _TOOL_CALL_SOFT_CAP_LOCK_KEY,
    _TOOL_CALL_SOFT_CAP_WARNINGS_KEY,
    _TOOL_CANCEL_DRAIN_FALLBACK_SECONDS,
    _TOOL_SHARED_STATE_LOCK_HELPER_KEY,
    _annotate_tool_result_event,
    _append_soft_cap_warning_to_content,
    _coerce_non_negative_int,
    _contract_hallucination_hint,
    _dispatch_replay_metadata,
    _helpers_of,
    _merge_soft_cap_warning_metadata,
    _metadata_flag,
    _nesting_exceeds,
    _record_tool_call_soft_cap_warning,
    _resolve_tool_timeout_seconds,
    _run_cancel_event,
    _tool_cancel_drain_seconds,
    clear_run_scoped_helpers,
    consume_sandbox_down_injection_signal,
)
from protocore.contracts.types import ToolCall
from protocore.contracts.verification import EvidenceProducerBinding, EvidenceRecord
from protocore.runtime.tool_permission import (
    ToolPermissionDecision,
    ToolPermissionOutcome,
)

_logger = logging.getLogger(__name__)

# Every pattern the dispatcher matches on, compiled on both sides from the
# same source. The matching itself is native; a caller that wants to ask a
# pattern directly — to explain a signature, or to recognise the same failure
# in its own logs — gets a real compiled one.
_SUPERVISOR_URL_PATTERN = re.compile(_SUPERVISOR_URL_PATTERN_SOURCE, re.IGNORECASE)
_UUID_RE = re.compile(_UUID_PATTERN_SOURCE)
_HEX_TOKEN_RE = re.compile(_HEX_TOKEN_PATTERN_SOURCE)
_NUMBER_RE = re.compile(_NUMBER_PATTERN_SOURCE)
_TIMEOUT_DURATION_RE = re.compile(_TIMEOUT_DURATION_PATTERN_SOURCE)
_QUOTED_REGEX = re.compile(_QUOTED_PATTERN_SOURCE)
_FILE_PATH_REGEX = re.compile(_FILE_PATH_PATTERN_SOURCE)
_SANDBOX_DOWN_PATTERNS = re.compile(_SANDBOX_DOWN_PATTERN_SOURCE, re.IGNORECASE)
_BASH_CMD_MISSING_PATTERNS = re.compile(_BASH_CMD_MISSING_PATTERN_SOURCE, re.IGNORECASE)
_STRING_TYPE_VALIDATION_PATTERN = re.compile(_STRING_TYPE_VALIDATION_PATTERN_SOURCE)
_CONTRACT_HALLUCINATION = re.compile(_CONTRACT_HALLUCINATION_PATTERN_SOURCE)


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


async def _invoke_tool_raced_with_cancel(
    *,
    tool: Any,
    ctx: Any,
    final_args: dict[str, Any],
    effective_timeout: float,
    cancel_event: asyncio.Event,
) -> Any:
    """Await one tool invocation while racing the run's cancel event.

    The dispatcher runs this race natively; this is the same race as a Python
    coroutine, for a caller that drives a tool invocation of its own — a host's
    own executor, a test harness — and needs a cancel to land promptly rather
    than after the whole tool has run.

    Both branches cancel and drain the loser, because waiting on a set of tasks
    leaves the one that did not finish still running; and the ``finally`` guard
    covers a cancel of this coroutine itself, so neither child task leaks.
    """
    # A cancel that landed before this point means the tool never starts. A
    # coroutine body runs up to its first await as soon as it is created, so
    # even building the task would let a post-cancel tool begin.
    if cancel_event.is_set():
        _logger.warning(
            "DIAG tool_dispatch.cancelled_before_invoke tool=%s run=%s — "
            "cancel already set; not starting the tool",
            getattr(tool, "name", type(tool).__name__),
            ctx.run_id,
        )
        raise ToolDispatchCancelled(f"tool dispatch cancelled for run {ctx.run_id!r}")

    tool_task: asyncio.Task[Any] = asyncio.ensure_future(
        asyncio.wait_for(tool.invoke(ctx, final_args), timeout=effective_timeout)
    )
    cancel_task: asyncio.Task[Any] = asyncio.ensure_future(cancel_event.wait())
    try:
        done, _pending = await asyncio.wait(
            {tool_task, cancel_task},
            return_when=asyncio.FIRST_COMPLETED,
        )
    except asyncio.CancelledError:
        for task in (tool_task, cancel_task):
            if not task.done():
                task.cancel()
        for task in (tool_task, cancel_task):
            with contextlib.suppress(asyncio.CancelledError, Exception):
                await task
        raise

    if cancel_event.is_set() and tool_task not in done:
        tool_task.cancel()
        drain = _tool_cancel_drain_seconds(ctx)
        with contextlib.suppress(asyncio.CancelledError, Exception):
            await asyncio.wait_for(tool_task, timeout=drain)
        _logger.warning(
            "DIAG tool_dispatch.cancelled_in_flight tool=%s run=%s — "
            "run cancel raced the in-flight tool task; raising cancelled",
            getattr(tool, "name", type(tool).__name__),
            ctx.run_id,
        )
        raise ToolDispatchCancelled(f"tool dispatch cancelled for run {ctx.run_id!r}")

    if not cancel_task.done():
        cancel_task.cancel()
        with contextlib.suppress(asyncio.CancelledError, Exception):
            await cancel_task
    return await tool_task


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
    "_BASH_CMD_MISSING_PATTERNS",
    "_CONSECUTIVE_ERROR_STATE_KEY",
    "_CONTRACT_HALLUCINATION",
    "_DEFAULT_CONSECUTIVE_ERROR_CAP",
    "_DEFAULT_SANDBOX_DOWN_THRESHOLD",
    "_DEFAULT_STRING_TYPE_TERMINAL_CAP",
    "_FILE_PATH_REGEX",
    "_HEX_TOKEN_RE",
    "_NUMBER_RE",
    "_QUOTED_REGEX",
    "_SANDBOX_DOWN_CANONICAL_SUFFIX",
    "_SANDBOX_DOWN_INJECTION_PENDING_KEY",
    "_SANDBOX_DOWN_PATTERNS",
    "_SANDBOX_DOWN_STREAK_STATE_KEY",
    "_STRING_TYPE_CANONICAL_MARKER",
    "_STRING_TYPE_STREAK_STATE_KEY",
    "_STRING_TYPE_VALIDATION_PATTERN",
    "_SUPERVISOR_URL_PATTERN",
    "_TIMEOUT_DURATION_RE",
    "_TOOL_CALL_SOFT_CAP_COUNTS_KEY",
    "_TOOL_CALL_SOFT_CAP_LOCK_KEY",
    "_TOOL_CALL_SOFT_CAP_WARNINGS_KEY",
    "_TOOL_CANCEL_DRAIN_FALLBACK_SECONDS",
    "_TOOL_SHARED_STATE_LOCK_HELPER_KEY",
    "_UUID_RE",
    "DispatchErrorKind",
    "DispatchOutcome",
    "ToolDispatchCancelled",
    "ToolDispatcher",
    "ToolPermissionDecision",
    "ToolPermissionOutcome",
    "_annotate_tool_result_event",
    "_append_soft_cap_warning_to_content",
    "_coerce_non_negative_int",
    "_contract_hallucination_hint",
    "_dispatch_replay_metadata",
    "_helpers_of",
    "_invoke_tool_raced_with_cancel",
    "_logger",
    "_merge_soft_cap_warning_metadata",
    "_metadata_flag",
    "_nesting_exceeds",
    "_record_tool_call_soft_cap_warning",
    "_resolve_tool_timeout_seconds",
    "_run_cancel_event",
    "_tool_cancel_drain_seconds",
    "clear_run_scoped_helpers",
    "consume_sandbox_down_injection_signal",
]
