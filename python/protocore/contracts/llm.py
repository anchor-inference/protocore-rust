# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""LLM contracts — native models, Python Protocol + errors."""
from __future__ import annotations

from collections.abc import AsyncIterator, Sequence
from enum import StrEnum
from typing import Any, Literal, Protocol, runtime_checkable

from protocore._native.contracts.llm import (
    CacheBreakpoint,
    LLMObservabilityContext,
    LLMRequest,
    LLMResponse,
    LLMResponseUsage,
    LLMStreamEvent,
    ProviderDelta,
)
from protocore.contracts.types import Message, StopReason, ToolDefinition


class ProviderDeltaKind(StrEnum):
    """Normalised provider-stream delta kinds.

    Adapters translate upstream provider events (Anthropic SSE, OpenAI
    chat.completions stream, vLLM custom stream, ...) into a sequence of
    :class:`ProviderDelta` envelopes keyed on these kinds.
    """

    text = "text"
    thinking = "thinking"
    progress = "progress"
    tool_use_start = "tool_use_start"
    tool_use_input = "tool_use_input"
    tool_use_stop = "tool_use_stop"
    finish = "finish"
    usage = "usage"


class LLMError(Exception):
    """Base for all LLM provider errors."""


class LLMRateLimitError(LLMError):
    """Provider returned 429 / rate-limit signal."""


class LLMTimeoutError(LLMError):
    """Provider request timed out."""


class LLMContextWindowExceeded(LLMError):
    """Request exceeded provider context window."""


class LLMProviderError(LLMError):
    """Provider-level error."""


class LLMStreamIdleError(LLMError):
    """LLM stream produced no deltas within the idle-timeout window."""


class MaxOutputTokensExhausted(LLMError):
    """Max-output-token recovery loop exhausted."""


@runtime_checkable
class ILLMProvider(Protocol):
    def stream_with_tools(
        self, request: LLMRequest
    ) -> AsyncIterator[LLMStreamEvent | ProviderDelta]: ...

    async def complete_structured(
        self,
        request: LLMRequest,
        response_schema: dict[str, Any],
    ) -> LLMResponse: ...

    async def complete_text(self, request: LLMRequest) -> LLMResponse: ...

    def count_tokens(self, text: str, model: str | None = None) -> int: ...


@runtime_checkable
class IProviderChain(Protocol):
    def current(self) -> ILLMProvider: ...

    def current_model_name(self) -> str: ...

    async def advance(self, *, reason: str) -> bool: ...

    def attempted(self) -> Sequence[tuple[str, str]]: ...


__all__ = [
    "CacheBreakpoint",
    "ILLMProvider",
    "IProviderChain",
    "LLMContextWindowExceeded",
    "LLMError",
    "LLMObservabilityContext",
    "LLMProviderError",
    "LLMRateLimitError",
    "LLMRequest",
    "LLMResponse",
    "LLMResponseUsage",
    "LLMStreamEvent",
    "LLMStreamIdleError",
    "LLMTimeoutError",
    "MaxOutputTokensExhausted",
    "ProviderDelta",
    "ProviderDeltaKind",
]
