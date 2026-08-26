# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Native conversation types (Rust via PyO3)."""
from __future__ import annotations

from pydantic_core import core_schema

from protocore._native.contracts.types import (
    PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    AgentEnvelope,
    BlobMetadata,
    BlockVisibility,
    CompactionSourceRef,
    ContentBlockKind,
    EnvelopeKind,
    Event,
    ExecutionReport,
    HookEvent,
    ImageRefBlock,
    LLMCallRecord,
    Message,
    MessageRole,
    Run,
    RunState,
    RunStatus,
    Session,
    SkillManifest,
    StopReason,
    SubagentDef,
    SubagentResult,
    SubagentTask,
    TextBlock,
    ThinkingBlock,
    Todo,
    TodoStatus,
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

# Remaining metadata keys match the community wire values.
TERMINAL_TOOL_METADATA_KEY = "protocore.terminal_tool"
TERMINAL_TOOL_STATUS_COMPLETED = "completed"
TERMINAL_TOOL_STATUS_METADATA_KEY = "protocore.terminal_status"
TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY = (
    "protocore.consecutive_error_cap_eligible"
)
TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY = "protocore.count_as_tool_error"


def _install_pydantic_schema(cls: type) -> None:
    @classmethod
    def __get_pydantic_core_schema__(cls_, source, handler):  # noqa: ARG001
        def validate(value):
            if isinstance(value, source):
                return value
            if hasattr(source, "model_validate"):
                return source.model_validate(value)
            return source(value)

        return core_schema.no_info_plain_validator_function(validate)

    cls.__get_pydantic_core_schema__ = __get_pydantic_core_schema__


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
    MessageRole,
    RunStatus,
    ContentBlockKind,
    BlockVisibility,
    EnvelopeKind,
    StopReason,
    HookEvent,
    TodoStatus,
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
    "PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY",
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
    "Todo",
    "TodoStatus",
    "ThinkingBlock",
    "ToolCall",
    "ToolCallRecord",
    "ToolDefinition",
    "ToolParameterSchema",
    "ToolPrecondition",
    "ToolResult",
    "ToolResultBlock",
    "ToolUseBlock",
]
