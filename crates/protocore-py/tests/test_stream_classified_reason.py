# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The terminal ``error`` event carries a verdict's reason as the pin does:
``getattr(reason, "value", reason)``, the value itself - an HTTP status
stays the number the host put there (``query.py:6396-6411``)."""

from __future__ import annotations

import enum
from dataclasses import dataclass
from typing import Any

import pytest

from protocore.contracts.llm import LLMProviderError
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.events import EventType
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Reason(enum.Enum):
    throttled = 429


@dataclass(frozen=True, slots=True)
class _Verdict:
    reason: Any
    retryable: bool = False
    should_fallback: bool = False


class _Failing:
    def __init__(self, verdict: _Verdict) -> None:
        self._verdict = verdict

    async def stream_with_tools(self, request: Any) -> Any:
        exc = LLMProviderError("provider blew up")
        object.__setattr__(exc, "classified", self._verdict)
        raise exc
        yield  # pragma: no cover

    async def complete_structured(self, request: Any, schema: Any) -> Any:
        raise AssertionError("not called")

    async def complete_text(self, request: Any) -> Any:
        raise AssertionError("not called")

    def count_tokens(self, text: str, model: str | None = None) -> int:
        return len(text) // 4


async def _error_payload(reason: Any) -> dict[str, Any]:
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            rc=LoopConstants(),
        ),
        llm_provider=_Failing(_Verdict(reason=reason)),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    user = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    events = [event async for event in engine.run(user)]
    errors = [e for e in events if e.type is EventType.ERROR]
    assert errors, [e.type for e in events]
    return errors[0].payload


@pytest.mark.parametrize(
    ("reason", "expected"),
    [(429, 429), (_Reason.throttled, 429), ("provider_policy_blocked", "provider_policy_blocked")],
    ids=["int", "enum", "str"],
)
async def test_the_reason_is_the_value_the_host_gave(reason: Any, expected: Any) -> None:
    payload = await _error_payload(reason)
    # The pin: ``error_payload["classified_reason"] = getattr(reason, "value", reason)``.
    assert payload["classified_reason"] == expected
    assert type(payload["classified_reason"]) is type(expected)
    assert payload["retryable"] is False
    assert payload["should_fallback"] is False
