# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Native conversation types (Rust via PyO3)."""
from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Any, Literal

from pydantic_core import core_schema

from protocore._native.contracts.types import (
    PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    _reject_non_finite_floats,
    _scan_for_non_finite,
    _utcnow,
    AgentEnvelope,
    BlobMetadata,
    CompactionSourceRef,
    Event,
    ExecutionReport,
    ImageRefBlock,
    LLMCallRecord,
    Message,
    Run,
    RunState,
    Session,
    SkillManifest,
    SubagentDef,
    SubagentResult,
    SubagentTask,
    TextBlock,
    ThinkingBlock,
    Todo,
    ToolCall,
    ToolCallRecord,
    ToolDefinition,
    ToolParameterSchema,
    ToolPrecondition,
    ToolResult,
    ToolResultBlock,
    ToolUseBlock,
)
from protocore._native.contracts.attempt_ledger import (
    AttemptLedger,
    DeliverableDeclaration,
)


class MessageRole(StrEnum):
    """Anthropic-aligned message roles."""

    system = "system"
    user = "user"
    assistant = "assistant"
    tool = "tool"


class StopReason(StrEnum):
    """Why a turn terminated. Drives loop policy."""

    end_turn = "end_turn"
    tool_use = "tool_use"
    max_tokens = "max_tokens"
    max_turns = "max_turns"
    stop_sequence = "stop_sequence"
    error = "error"
    cancelled = "cancelled"


class RunStatus(StrEnum):
    """Persistent run state. Mirrors PG ``runs.status`` column.

    ``partial`` is the terminal status assigned to a run that completed its
    agent loop but accumulated one or more tool dispatch errors
    (``runs.tool_errors_count > 0``). It is functionally terminal — distinct
    from ``completed`` (no tool errors) and from ``error`` (engine itself
    failed).
    """

    queued = "queued"
    running = "running"
    completed = "completed"
    partial = "partial"
    error = "error"
    cancelled = "cancelled"
    incomplete = "incomplete"
    paused = "paused"


class HookEvent(StrEnum):
    """The 10 hook events.

    Spec lives in core; executor (HTTP POST URL / LLM-as-hook prompt) is
    the host. 8 base events + ``subagent_start`` (sync, can DENY) +
    ``subagent_stop`` (async, observer only) for subagent observability.
    """

    pre_tool_use = "pre_tool_use"
    post_tool_use = "post_tool_use"
    user_prompt_submit = "user_prompt_submit"
    session_start = "session_start"
    session_end = "session_end"
    pre_compact = "pre_compact"
    post_compact = "post_compact"
    file_changed = "file_changed"
    subagent_start = "subagent_start"
    subagent_stop = "subagent_stop"


class ContentBlockKind(StrEnum):
    """Content block kinds. Anthropic-aligned + thinking + image_ref."""

    text = "text"
    tool_use = "tool_use"
    tool_result = "tool_result"
    thinking = "thinking"
    image_ref = "image_ref"


class BlockVisibility(StrEnum):
    """Where one content block belongs in a reader's prose stream.

    ``PUBLIC``
        Prose addressed to the person who asked. Open a bubble.
    ``COLLAPSED``
        Real content that is not prose — the model's narration between tool
        calls, its reasoning, a tool's result body. Renderable as a chip or an
        expandable detail, never as a message of its own.
    ``HIDDEN``
        Content the reader is not shown at all (redacted reasoning).
    ``DEBUG``
        Diagnostics for an operator surface, never for an end user.

    ``PUBLIC`` is the default everywhere, so a consumer that does not know the
    field behaves exactly as one that predates it.
    """

    PUBLIC = "public"
    COLLAPSED = "collapsed"
    HIDDEN = "hidden"
    DEBUG = "debug"


class TodoStatus(StrEnum):
    pending = "pending"
    in_progress = "in_progress"
    completed = "completed"
    blocked = "blocked"


class EnvelopeKind(StrEnum):
    task = "task"
    control = "control"
    result = "result"
    error = "error"


# Remaining metadata keys match the community wire values.
TERMINAL_TOOL_METADATA_KEY = "protocore.terminal_tool"
TERMINAL_TOOL_STATUS_COMPLETED = "completed"
TERMINAL_TOOL_STATUS_METADATA_KEY = "protocore.terminal_status"
TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY = (
    "protocore.consecutive_error_cap_eligible"
)
TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY = "protocore.count_as_tool_error"
PENDING_READS_METADATA_KEY = "protocore.pending_reads"
SYNTHETIC_RECOVERY_METADATA_KEY = "protocore.synthetic_recovery"
# The recovery names a message's metadata carries, declared once on the crate
# beside the predicates that have to tell the runtime's own scaffolding from
# something the model said.
from protocore._native.contracts.types import (  # noqa: E402
    SYNTHETIC_RECOVERY_CIRCUIT_BREAKER,
    SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL,
    SYNTHETIC_RECOVERY_LONGFILE_CONTINUE,
    SYNTHETIC_RECOVERY_LONGFILE_SALVAGE,
    SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL,
    SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE,
    SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE,
    SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
    SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY,
    SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    SYNTHETIC_RECOVERY_SANDBOX_DOWN_NUDGE,
    SYNTHETIC_RECOVERY_TERMINAL_REPAIR,
    SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE,
    SYNTHETIC_RECOVERY_THINKING_CONTINUE,
    SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE,
)
COMPACTION_SUMMARY_METADATA_KEY = "protocore.compaction_summary"
COMPACTION_REFERENCE_METADATA_KEY = "protocore.compaction_reference"
SESSION_HISTORY_SEED_METADATA_KEY = "protocore.session_history_seed"


def _install_pydantic_schema(cls: type) -> None:
    """Let pydantic both check and describe one of these where a model belongs.

    A host declares one of these types on a pydantic model or on an HTTP
    endpoint and needs two answers: the value checked, and the type described.
    Both are hung on the class here, because a native type is not a pydantic
    model and there is no declaration for pydantic to read either answer out of.

    The check is a plain function, which pydantic cannot describe on its own.
    Naming it — giving the schema a reference — puts the description in the
    surrounding document's definitions under the class's own name rather than
    inline at every use. What goes there is the class's own schema with every
    nested type written out, because the document it lands in is not the one
    those names were resolved against, and a citation nothing answers is worse
    than a type written out in full.
    """

    @classmethod
    def __get_pydantic_core_schema__(cls_, source, handler):  # noqa: ARG001
        def validate(value):
            if isinstance(value, source):
                return value
            if hasattr(source, "model_validate"):
                return source.model_validate(value)
            return source(value)

        return core_schema.no_info_plain_validator_function(
            validate,
            ref=f"{source.__module__}.{source.__name__}:{id(source)}",
        )

    @classmethod
    def __get_pydantic_json_schema__(cls_, schema, handler):  # noqa: ARG001
        return cls_._inline_json_schema()

    cls.__get_pydantic_core_schema__ = __get_pydantic_core_schema__
    cls.__get_pydantic_json_schema__ = __get_pydantic_json_schema__


for _cls in (
    TextBlock,
    ThinkingBlock,
    ImageRefBlock,
    ToolUseBlock,
    ToolResultBlock,
    Message,
    ToolCall,
    ToolResult,
    Event,
    AgentEnvelope,
    ToolDefinition,
    ToolParameterSchema,
    Run,
    RunState,
    Session,
    Todo,
    SkillManifest,
    SubagentDef,
    SubagentResult,
    SubagentTask,
    BlobMetadata,
    ToolPrecondition,
    CompactionSourceRef,
    LLMCallRecord,
    ToolCallRecord,
    ExecutionReport,
):
    _install_pydantic_schema(_cls)

ContentBlock = (
    TextBlock | ThinkingBlock | ImageRefBlock | ToolUseBlock | ToolResultBlock
)

__all__ = [
    "COMPACTION_REFERENCE_METADATA_KEY",
    "COMPACTION_SUMMARY_METADATA_KEY",
    "PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY",
    "PENDING_READS_METADATA_KEY",
    "SESSION_HISTORY_SEED_METADATA_KEY",
    "SYNTHETIC_RECOVERY_CIRCUIT_BREAKER",
    "SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL",
    "SYNTHETIC_RECOVERY_LONGFILE_CONTINUE",
    "SYNTHETIC_RECOVERY_LONGFILE_SALVAGE",
    "SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL",
    "SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE",
    "SYNTHETIC_RECOVERY_METADATA_KEY",
    "SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE",
    "SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY",
    "SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY",
    "SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR",
    "SYNTHETIC_RECOVERY_SANDBOX_DOWN_NUDGE",
    "SYNTHETIC_RECOVERY_TERMINAL_REPAIR",
    "SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE",
    "SYNTHETIC_RECOVERY_THINKING_CONTINUE",
    "SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE",
    "TERMINAL_TOOL_METADATA_KEY",
    "TERMINAL_TOOL_STATUS_COMPLETED",
    "TERMINAL_TOOL_STATUS_METADATA_KEY",
    "TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY",
    "TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY",
    "AgentEnvelope",
    "AttemptLedger",
    "BlobMetadata",
    "BlockVisibility",
    "CompactionSourceRef",
    "ContentBlock",
    "ContentBlockKind",
    "DeliverableDeclaration",
    "EnvelopeKind",
    "Event",
    "ExecutionReport",
    "HookEvent",
    "ImageRefBlock",
    "LLMCallRecord",
    "Message",
    "MessageRole",
    "Run",
    "RunState",
    "RunStatus",
    "Session",
    "SkillManifest",
    "StopReason",
    "SubagentDef",
    "SubagentResult",
    "SubagentTask",
    "TextBlock",
    "ThinkingBlock",
    "Todo",
    "TodoStatus",
    "ToolCall",
    "ToolCallRecord",
    "ToolDefinition",
    "ToolParameterSchema",
    "ToolPrecondition",
    "ToolResult",
    "ToolResultBlock",
    "ToolUseBlock",
    "_reject_non_finite_floats",
    "_scan_for_non_finite",
    "_utcnow",
]
