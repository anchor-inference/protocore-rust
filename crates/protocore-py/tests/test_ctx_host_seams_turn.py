# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Names the reference looks up in a module at every call, replaced by the host.

* ``protocore.runtime.context.manager.run_tier2_summarisation`` and
  ``run_tier3_fold``: the manager's pass calls the replacement, keyword for
  keyword, and counts it as the tier;
* ``protocore.runtime.request_budget.estimate_request_prompt_tokens``: a turn
  sizes its request on the replacement's answer (asked once per request);
* ``protocore.runtime.correctness_bind.fire_lifecycle``: a turn fires its
  lifecycle coordinates through the replacement and honours its verdict.
"""
from __future__ import annotations

from typing import Any

import pytest

import protocore.runtime.correctness_bind as correctness_bind
import protocore.runtime.request_budget as request_budget
from protocore.contracts.llm import LLMRequest, LLMResponse
from protocore.contracts.middleware import LifecycleOutcome, LifecycleVerdict
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import (
    COMPACTION_SUMMARY_METADATA_KEY,
    HookEvent,
    Message,
    MessageRole,
    TextBlock,
)
from protocore.runtime.context import manager as manager_module
from protocore.runtime.context.compaction import CompactionState
from protocore.runtime.context.manager import ContextManager
from protocore.runtime.events import EventType
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query import _run_compaction
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Summariser(InMemoryLLMProvider):
    async def complete_text(self, request: LLMRequest) -> LLMResponse:
        self.queue_response(text="## Progress\ncondensed")
        return await super().complete_text(request)


def _current_run_history() -> list[Message]:
    return [
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="prior task " * 1_200)]),
        Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="prior answer " * 1_200)]),
        Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="ok")]),
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="another task " * 1_200)]),
        Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="answer two " * 1_200)]),
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="CURRENT TASK VERBATIM")]),
    ]


@pytest.mark.asyncio
async def test_a_replaced_summariser_tier_is_called_with_the_pins_keywords(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: list[dict[str, Any]] = []

    async def _tier2(**kwargs: Any) -> None:
        seen.append(kwargs)
        raise RuntimeError("summariser pool gone")

    monkeypatch.setattr(manager_module, "run_tier2_summarisation", _tier2)
    manager = ContextManager(
        rc=LoopConstants(model_context_window=65_536),
        blob_store=InMemoryBlobStore(),
        compaction_llm=_Summariser(),
    )
    state = CompactionState()
    history = _current_run_history()
    await manager.run_compaction(
        history=history, compaction_state=state, tenant_id="t", model_name="m"
    )
    assert len(seen) == 1
    assert seen[0]["history"] is history
    assert seen[0]["state"] is state
    assert seen[0]["tenant_id"] == "t"
    assert state.retry_count == 1


def _foldable_history() -> list[Message]:
    history = [Message(role=MessageRole.user, content_blocks=[TextBlock(text="the task")])]
    for index in range(10):
        history.append(
            Message(
                role=MessageRole.user,
                content_blocks=[
                    TextBlock(
                        text=f"<compacted-turn id='k{index}'>summary {index} "
                        + "w " * 60
                        + "</compacted-turn>"
                    )
                ],
                metadata={COMPACTION_SUMMARY_METADATA_KEY: True},
            )
        )
    history.append(Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="tail")]))
    history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="recent")]))
    return history


@pytest.mark.asyncio
async def test_a_replaced_fold_is_called_with_the_pins_keywords(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    seen: list[dict[str, Any]] = []

    async def _fold(**kwargs: Any) -> None:
        seen.append(kwargs)
        raise MemoryError("the fold could not be built")

    monkeypatch.setattr(manager_module, "run_tier3_fold", _fold)
    manager = ContextManager(
        rc=LoopConstants(
            model_context_window=1_024,
            request_context_safety_tokens=0,
            compaction_keep_recent_turns=2,
            compaction_fold_min_messages=4,
            compaction_fold_min_tokens=0,
            compaction_fold_keep_operator_turns=0,
        ),
        blob_store=InMemoryBlobStore(),
        compaction_llm=InMemoryLLMProvider(),
    )
    history = _foldable_history()
    attempt = await manager.run_compaction(
        history=history, compaction_state=CompactionState(), tenant_id="t1", model_name="mock"
    )
    assert len(seen) == 1
    assert seen[0]["history"] is history
    assert attempt.tier3 is not None and attempt.tier3.spans_folded == 0


def _engine(**rc: Any) -> QueryEngine:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hello")
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(**{"model_context_window": 65_536, **rc}),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


@pytest.mark.asyncio
async def test_a_replaced_request_estimate_sizes_the_turns_request(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    engine = _engine(llm_output_max_tokens_ratio=0.125)
    asked: list[int] = []

    def _estimate(request: LLMRequest, constants: LoopConstants) -> int:
        asked.append(request.max_tokens)
        return constants.model_context_window - constants.request_context_safety_tokens - 1_000

    monkeypatch.setattr(request_budget, "estimate_request_prompt_tokens", _estimate)
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    [event async for event in engine.run(message)]
    assert len(asked) == 1
    # The request went out clipped to what the replacement left of the window.
    assert engine.llm.calls[0].max_tokens == 1_000


@pytest.mark.asyncio
async def test_a_replaced_fire_lifecycle_is_the_turns_coordinate(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    engine = _engine(compaction_keep_recent_turns=1)
    engine.history.extend(_current_run_history())
    engine.transition_to(LoopState.RUNNING)
    fired: list[str] = []

    async def _fire(engine_: Any, event: HookEvent, payload: Any) -> Any:
        fired.append(event.value)
        return (
            LifecycleOutcome(payload=dict(payload), verdict=LifecycleVerdict.deny, reason="not now"),
            None,
        )

    monkeypatch.setattr(correctness_bind, "fire_lifecycle", _fire)
    engine.context_manager.has_proactive_work = lambda *_a, **_k: True  # type: ignore[method-assign]
    events = [event async for event in _run_compaction(engine, force=True)]
    assert fired == ["pre_compact"]
    assert engine.state is LoopState.RUNNING
    assert [e.payload.get("reason") for e in events if e.type is EventType.STATE_CHANGED][
        -1
    ] == "compaction_refused_by_hook"
