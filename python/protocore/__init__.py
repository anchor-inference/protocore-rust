# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The same notice covers every file in this package. See LICENSE for the full
# text and NOTICE for what it asks of you.
"""Protocore — protocol-first pure core, translated to Rust.

The import name is ``protocore`` and the surface is the one the reference
publishes, so a host installs this instead of the reference wheel and changes
nothing. The data types, the runtime and the turn loop are a native extension;
the protocols, the exception hierarchy, the plugin dispatcher, the prompt
templates and the tool decorator stay Python, each because it is the
interpreter's own machinery rather than anything this translation has an
opinion about.

Public API:
    - the interface contracts in :mod:`protocore.contracts`
    - the core type system (Message, ToolCall, Event, Run, Session, …)
    - :class:`~protocore.contracts.runtime_constants.RuntimeConstants`
    - :class:`~protocore.events.EventBus` + :class:`~protocore.events.EventName`
    - :class:`~protocore.hooks.HookManager`
    - :class:`~protocore.safety.DefaultShellSafetyPolicy`
    - :func:`~protocore.tools.tool`
    - :func:`~protocore.ingress.parse_envelope` and the JSON readers
    - the runtime helpers under :mod:`protocore.runtime`

The turn loop is :class:`~protocore.runtime.query_engine.QueryEngine` and
:func:`~protocore.runtime.query.query`, exactly where the reference keeps them.

``docs/substitution.md`` says what differs and why.
"""
from __future__ import annotations

from protocore.constants import (
    DEFAULT_MODEL,
    MAX_ARTIFACTS,
    MAX_DELEGATE_TASK_CHARS,
    MAX_ENVELOPE_PAYLOAD_CHARS,
    MAX_LLM_CALL_DETAILS,
    MAX_REPORT_EVENTS,
    MAX_STRUCTURED_JSON_CHARS,
    MAX_SUBAGENT_RUNS,
    MAX_TOOL_CALL_ARGUMENT_BYTES,
    MAX_TOOL_CALL_DETAILS,
    MAX_WARNINGS,
    PROTOCOL_COMPACTED_TOOL_RESULT_V1,
    PROTOCOL_VERSION,
)
from protocore.contracts import (
    AgentEnvelope,
    BlobMetadata,
    CompactionSourceRef,
    ContentBlock,
    ContentBlockKind,
    EnvelopeKind,
    Event,
    ExecutionReport,
    HookEvent,
    HookResult,
    HookSpec,
    IAgentDispatch,
    IBlobStore,
    IEventStream,
    IHookManager,
    ILLMProvider,
    IRunStore,
    ISearchIndex,
    ISessionStore,
    ISkillStore,
    ITodoStorage,
    IToolRegistry,
    LLMObservabilityContext,
    LLMRequest,
    LLMResponse,
    Message,
    MessageRole,
    Run,
    RunState,
    RunStatus,
    RuntimeConstants,
    RuntimeConstantsProvider,
    Session,
    SkillBundle,
    SkillIndexEntry,
    SkillManifest,
    StopReason,
    SubagentDef,
    SubagentResult,
    SubagentTask,
    TextBlock,
    ThinkingBlock,
    Todo,
    TodoStatus,
    Tool,
    ToolCall,
    ToolContext,
    ToolDefinition,
    ToolError,
    ToolInvocationError,
    ToolParameterSchema,
    ToolPolicyDenied,
    ToolPrecondition,
    ToolResult,
    ToolVisibilityPolicy,
)
from protocore.events import EventBus, EventName
from protocore.hooks import HookManager
from protocore.ingress import EnvelopeParseError, parse_envelope, serialize_envelope
from protocore.json_utils import (
    JsonOutputParser,
    OutputParserException,
    PartialJSONParser,
    RobustStreamingJSONParser,
    StreamingJSONParser,
    is_strict_json_text,
    parse_complete_json,
    parse_complete_json_any,
    strip_thinking,
    strip_thinking_tokens,
    structured_json_candidates,
    structured_json_strings,
)
from protocore.runtime.runtime_constants import (
    StaticRuntimeConstantsProvider,
    default_runtime_constants,
)
from protocore.runtime.token_counting import (
    LanguageProfile,
    chars_per_token,
    detect_profile,
    estimate_tokens,
)
from protocore.safety import DefaultShellSafetyPolicy, ShellPolicyDecision
from protocore.tools import tool

__version__ = "2.0.0-alpha.1"
"""The version the package reports, character for character as the reference
states it.

The reference's module-level version and its distribution metadata do not
agree, and a host that reads one of them off ``import protocore`` reads this
one — so this is the string that has to match. What is installed is a separate
question, asked of the installer: ``importlib.metadata.version`` answers for
the distribution that supplied the package, and ``packages_distributions()``
says which distribution that is.
"""

__upstream_commit__ = "c326b1a7ad6eab880a37e98d4d48a8ba9fba52d4"
"""The reference commit this translation was made against."""

# Categorized re-export surface — intentionally NOT alphabetically sorted.
__all__ = [  # noqa: RUF022
    # Constants
    "DEFAULT_MODEL",
    "MAX_ARTIFACTS",
    "MAX_DELEGATE_TASK_CHARS",
    "MAX_ENVELOPE_PAYLOAD_CHARS",
    "MAX_LLM_CALL_DETAILS",
    "MAX_REPORT_EVENTS",
    "MAX_STRUCTURED_JSON_CHARS",
    "MAX_SUBAGENT_RUNS",
    "MAX_TOOL_CALL_ARGUMENT_BYTES",
    "MAX_TOOL_CALL_DETAILS",
    "MAX_WARNINGS",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1",
    "PROTOCOL_VERSION",
    # Contracts — interfaces
    "IAgentDispatch",
    "IBlobStore",
    "IEventStream",
    "IHookManager",
    "ILLMProvider",
    "IRunStore",
    "ISearchIndex",
    "ISessionStore",
    "ISkillStore",
    "IToolRegistry",
    "ITodoStorage",
    "Tool",
    # Contracts — types
    "AgentEnvelope",
    "BlobMetadata",
    "CompactionSourceRef",
    "ContentBlock",
    "ContentBlockKind",
    "EnvelopeKind",
    "Event",
    "ExecutionReport",
    "HookEvent",
    "HookResult",
    "HookSpec",
    "LLMRequest",
    "LLMObservabilityContext",
    "LLMResponse",
    "Message",
    "MessageRole",
    "Run",
    "RunState",
    "RunStatus",
    "RuntimeConstants",
    "RuntimeConstantsProvider",
    "Session",
    "SkillBundle",
    "SkillIndexEntry",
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
    "ToolContext",
    "ToolDefinition",
    "ToolError",
    "ToolInvocationError",
    "ToolParameterSchema",
    "ToolPolicyDenied",
    "ToolPrecondition",
    "ToolResult",
    "ToolVisibilityPolicy",
    # Runtime
    "DefaultShellSafetyPolicy",
    "EnvelopeParseError",
    "EventBus",
    "EventName",
    "HookManager",
    "JsonOutputParser",
    "LanguageProfile",
    "OutputParserException",
    "PartialJSONParser",
    "RobustStreamingJSONParser",
    "ShellPolicyDecision",
    "StaticRuntimeConstantsProvider",
    "StreamingJSONParser",
    "chars_per_token",
    "default_runtime_constants",
    "detect_profile",
    "estimate_tokens",
    "is_strict_json_text",
    "parse_complete_json",
    "parse_complete_json_any",
    "parse_envelope",
    "serialize_envelope",
    "strip_thinking",
    "strip_thinking_tokens",
    "structured_json_candidates",
    "structured_json_strings",
    "tool",
    # Version
    "__upstream_commit__",
    "__version__",
]
