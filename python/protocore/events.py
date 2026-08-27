# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""EventBus + EventName StrEnum — in-process typed pub/sub, native.

Distinct from :class:`~protocore.contracts.events.IEventStream`:

 - :class:`EventBus`: in-process pub/sub for sibling-handler signalling
 (handlers run in the same pod). Used by HookManager, ContextManager,
 and other in-process subsystems.
 - :class:`IEventStream`: cross-pod durable stream for SSE reconnect/replay.
"""
from __future__ import annotations

from collections.abc import Awaitable, Callable
from enum import StrEnum
from typing import Any

from protocore._native.events import EventBus
from protocore.logging_utils import get_logger

# The module's own logger. Everything here logs natively; this is the same
# logger under the same name, for a caller that reaches for it to raise or
# lower what this module says.
_logger = get_logger(__name__)



class EventName(StrEnum):
    """Typed event taxonomy.

    Categories:
        - Lifecycle: session_start, session_end, run_*, turn_*
        - LLM: llm_call_start, llm_call_end, llm_stream_*
        - Streaming (Anthropic-aligned): message_*, content_block_*, tool_use_*
        - Tools: tool_call_*, tool_dispatch_*, tool_permission_*
        - Compaction: compaction_*, snapshot_*
        - Hooks: hook_fired, hook_denied, hook_failed
        - Sandbox: sandbox_starting, sandbox_ready, sandbox_failed
        - Subagent: subagent_spawn, subagent_complete, subagent_failed
        - GC: gc_started, gc_completed
        - Audit: audit_emit
    """

    # ----- Lifecycle -----
    session_start = "session_start"
    session_end = "session_end"
    run_created = "run_created"
    run_started = "run_started"
    run_completed = "run_completed"
    run_failed = "run_failed"
    run_cancelled = "run_cancelled"
    turn_start = "turn_start"
    turn_end = "turn_end"

    # ----- LLM -----
    llm_call_start = "llm_call_start"
    llm_call_end = "llm_call_end"
    llm_call_failed = "llm_call_failed"
    llm_context_exceeded = "llm_context_exceeded"

    # ----- Streaming (Anthropic-aligned) -----
    message_start = "message_start"
    message_stop = "message_stop"
    content_block_start = "content_block_start"
    content_block_delta = "content_block_delta"
    content_block_stop = "content_block_stop"
    tool_use_start = "tool_use_start"
    tool_use_input_delta = "tool_use_input_delta"
    tool_use_stop = "tool_use_stop"

    # ----- Tools -----
    tool_call_start = "tool_call_start"
    tool_call_end = "tool_call_end"
    tool_call_failed = "tool_call_failed"
    tool_call_pending = "tool_call_pending"  # approval flow
    tool_permission_decided = "tool_permission_decided"
    tool_dispatch_start = "tool_dispatch_start"
    tool_dispatch_end = "tool_dispatch_end"
    tool_result_emitted = "tool_result_emitted"

    # ----- Tool surface -----
    tool_surface_resolved = "tool_surface_resolved"
    tool_retrieval_invoked = "tool_retrieval_invoked"
    tool_progressive_discovery = "tool_progressive_discovery"

    # ----- Compaction -----
    compaction_routine_start = "compaction_routine_start"
    compaction_routine_end = "compaction_routine_end"
    compaction_auto_start = "compaction_auto_start"
    compaction_auto_end = "compaction_auto_end"
    compaction_emergency_start = "compaction_emergency_start"
    compaction_emergency_end = "compaction_emergency_end"
    compaction_snapshot_persisted = "compaction_snapshot_persisted"
    compaction_recall_artifact = "compaction_recall_artifact"

    # ----- Hooks -----
    hook_fired = "hook_fired"
    hook_denied = "hook_denied"
    hook_failed = "hook_failed"
    hook_modified = "hook_modified"

    # ----- Sandbox -----
    sandbox_starting = "sandbox_starting"
    sandbox_ready = "sandbox_ready"
    sandbox_failed = "sandbox_failed"
    sandbox_teardown = "sandbox_teardown"

    # ----- Subagent -----
    subagent_spawn = "subagent_spawn"
    subagent_complete = "subagent_complete"
    subagent_failed = "subagent_failed"

    # ----- Skills -----
    skill_loaded = "skill_loaded"
    skill_load_failed = "skill_load_failed"
    skill_index_emitted = "skill_index_emitted"

    # ----- Workspace -----
    file_changed = "file_changed"
    workspace_policy_decision = "workspace_policy_decision"
    workspace_approval_requested = "workspace_approval_requested"
    workspace_approval_resolved = "workspace_approval_resolved"

    # ----- Collapse / safety -----
    collapse_detected = "collapse_detected"
    safety_policy_denied = "safety_policy_denied"

    # ----- Persistence -----
    blob_put = "blob_put"
    run_persisted = "run_persisted"
    session_persisted = "session_persisted"

    # ----- Token / budget -----
    # This is an event name, not a credential.
    token_budget_exceeded = "token_budget_exceeded"  # nosec B105
    iteration_budget_exceeded = "iteration_budget_exceeded"

    # ----- GC -----
    gc_started = "gc_started"
    gc_completed = "gc_completed"
    gc_failed = "gc_failed"

    # ----- Audit -----
    audit_emit = "audit_emit"

    # ----- Error -----
    error = "error"
    warning = "warning"


# Handler signature: synchronous or async, takes a payload dict.
type _HandlerSync = Callable[[dict[str, Any]], None]
type _HandlerAsync = Callable[[dict[str, Any]], Awaitable[None]]
type Handler = _HandlerSync | _HandlerAsync

__all__ = [
    "EventBus",
    "EventName",
    "Handler",
    "_HandlerAsync",
    "_HandlerSync",
    "_logger",
]
