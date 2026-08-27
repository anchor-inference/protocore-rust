# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``EventType`` — the per-turn streaming event taxonomy.

A block's visibility is stated on every ``content_block_start`` /
``content_block_stop`` and a durable :class:`~protocore.contracts.types.TextBlock`
can carry the same judgement as its own property, so the vocabulary belongs to
neither surface and is defined once, in the conversation types. It is
re-exported here because the stream event types are where a reader of the wire
format looks for it.
"""
from __future__ import annotations

from enum import StrEnum

from protocore.contracts.types import BlockVisibility


class EventType(StrEnum):
    """Per-turn streaming event taxonomy.

    Wire compatible with the Anthropic Messages API streaming events plus the
    extensions this runtime adds. Each value is the string surfaced to a client
    on the SSE ``event:`` line.
    """

    MESSAGE_START = "message_start"
    MESSAGE_STOP = "message_stop"
    CONTENT_BLOCK_START = "content_block_start"
    CONTENT_BLOCK_DELTA = "content_block_delta"
    CONTENT_BLOCK_STOP = "content_block_stop"
    TOOL_USE_START = "tool_use_start"
    TOOL_USE_INPUT_DELTA = "tool_use_input_delta"
    TOOL_USE_STOP = "tool_use_stop"
    TOOL_RESULT = "tool_result"
    TOOL_SURFACE_ADVERTISED = "tool_surface_advertised"
    ERROR = "error"
    SANDBOX_STARTING = "sandbox_starting"
    SANDBOX_READY = "sandbox_ready"
    SUBAGENT_SPAWN = "subagent_spawn"
    SUBAGENT_PROGRESS = "subagent_progress"
    SUBAGENT_COMPLETE = "subagent_complete"
    HOOK_FIRED = "hook_fired"
    TOOL_CALL_PENDING = "tool_call_pending"
    STATE_CHANGED = "state_changed"
    REASONING_STEP = "reasoning_step"
    RUN_STARTED = "run_started"
    HEARTBEAT = "heartbeat"
    COMPACTION_STARTED = "compaction_started"
    COMPACTION_COMPLETED = "compaction_completed"
    RUN_SETTLED = "run_settled"
    LOOP_GUARD_FIRED = "loop_guard_fired"
    TOOL_RESULT_EVICTED = "tool_result_evicted"
    STEER_QUEUED = "steer_queued"
    FOLLOW_UP_QUEUED = "follow_up_queued"
    QUEUE_UPDATE = "queue_update"
    MODEL_CHANGED = "model_changed"
    THINKING_CHANGED = "thinking_changed"
    BACKGROUND_TASK_UPDATED = "background_task_updated"
    BACKGROUND_WAKE = "background_wake"
    PROFILE_CHANGED = "profile_changed"
    COMPACT_CHECKPOINT = "compact_checkpoint"
    RULES_ACTIVATED = "rules_activated"
    PATH_DENIED = "path_denied"
    INTENT_COMMITTED = "intent_committed"
    USAGE_COMMITTED = "usage_committed"
    SESSION_FORKED = "session_forked"
    LANE_LOCKED = "lane_locked"
    RECOVERY_MARKED = "recovery_marked"
    CANDIDATE_READY = "candidate_ready"
    VERIFICATION_STARTED = "verification_started"
    VERIFICATION_REPORTED = "verification_reported"
    REPAIR_REQUESTED = "repair_requested"
    RELEASE_DECIDED = "release_decided"
    CANDIDATE_RELEASED = "candidate_released"


__all__ = ["BlockVisibility", "EventType"]
