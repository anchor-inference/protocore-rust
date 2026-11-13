# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The exact token count of a request near the edge of the window.

The native turn asks a provider that counts requests for the size of a
request whose estimate is within the margin of the limit, sets the
calibration from the count and sizes the request by it, as the reference
does; far from the edge, without the capability, or with counting switched
off, the provider is not asked and the request is the estimate's. The
compaction gate asks for the history's size near its trigger.
"""
from __future__ import annotations

from typing import Any

from protocore.contracts.types import Message, MessageRole, TextBlock

#: What the counting double answers, about 1.14 times the heuristic's
#: estimate of a NEAR request.
COUNT = 40_000


def _provider(counts: bool, *, fail: BaseException | None = None) -> Any:
    from protocore.tests_support.adapters import InMemoryLLMProvider

    class Counting(InMemoryLLMProvider):
        counted: list[Any]

        async def count_request_tokens(self, request: Any) -> int:
            self.counted.append(request)
            if fail is not None:
                raise fail
            return COUNT

    if counts:
        llm = Counting()
        llm.counted = []
    else:
        llm = InMemoryLLMProvider()
    for _ in range(3):
        llm.queue_response(text="hi there")
    return llm


def _engine(llm: Any, **rc: Any) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
            tool_rules_mark_key="k", rc=LoopConstants(**rc),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _message(words: int) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text="word " * words)])


async def _outcome(engine: Any, words: int) -> str:
    events = [event async for event in engine.run(_message(words))]
    return events[-1].payload["outcome"]


#: A margin of 0.1 asks the fit for a count from 90% of its clip limit
#: (49 152 - 1 024 - 6 144 = 41 984 tokens), and the compaction gate from
#: 90% of its trigger: a message of 28 000 words is between the two, so it
#: reaches the fit's count and not the gate's.
RC = {"exact_token_count_margin_ratio": 0.1}
NEAR = 28_000
FAR = 100


async def test_near_the_edge_the_count_sizes_the_request_and_sets_the_calibration() -> None:
    llm = _provider(counts=True)
    engine = _engine(llm, **RC)
    assert await _outcome(engine, NEAR) == "completed"
    assert len(llm.counted) == 1
    # The built request is what was counted: it carries the run's
    # observability, which the gate's bare history does not.
    assert llm.counted[0].observability is not None
    assert llm.calls, "the request went out"
    calibration = engine.config.rc.token_estimate_calibration
    assert 1.05 < calibration < 1.3
    assert engine._exact_count_model == "m"


async def test_far_from_the_edge_the_provider_is_not_asked() -> None:
    llm = _provider(counts=True)
    engine = _engine(llm, **RC)
    assert await _outcome(engine, FAR) == "completed"
    assert llm.counted == []
    assert engine.config.rc.token_estimate_calibration == 1.0


async def test_a_provider_that_does_not_count_is_sized_by_the_estimate() -> None:
    engine = _engine(_provider(counts=False), **RC)
    assert await _outcome(engine, NEAR) == "completed"
    assert engine.config.rc.token_estimate_calibration == 1.0


async def test_with_counting_switched_off_nothing_is_asked() -> None:
    llm = _provider(counts=True)
    engine = _engine(llm, exact_token_count_enabled=False, **RC)
    assert await _outcome(engine, NEAR) == "completed"
    assert llm.counted == []


async def test_a_count_that_fails_falls_back_to_the_estimate_and_backs_off() -> None:
    llm = _provider(counts=True, fail=RuntimeError("no route"))
    engine = _engine(llm, **RC)
    assert await _outcome(engine, NEAR) == "completed"
    assert len(llm.counted) == 1
    assert engine.config.rc.token_estimate_calibration == 1.0
    # The back-off holds for the rest of the run: the compaction gate, which
    # would ask near its trigger, does not.
    from protocore.runtime.query import _calibrate_near_compaction_trigger

    engine.history.append(_message(5_000))
    await _calibrate_near_compaction_trigger(engine)
    assert len(llm.counted) == 1


async def test_the_gate_counts_the_bare_history_near_the_trigger() -> None:
    from protocore.runtime.query import _calibrate_near_compaction_trigger

    llm = _provider(counts=True)
    engine = _engine(llm, exact_token_count_margin_ratio=0.5)
    engine.history.append(_message(30_000))
    await _calibrate_near_compaction_trigger(engine)
    assert len(llm.counted) == 1
    assert llm.counted[0].tools == [] and llm.counted[0].observability is None
    assert engine.config.rc.token_estimate_calibration > 1.0
    # Once the factor comes from a count of this model, the gate asks no more.
    await _calibrate_near_compaction_trigger(engine)
    assert len(llm.counted) == 1


async def test_the_gate_asks_nothing_far_from_the_trigger() -> None:
    from protocore.runtime.query import _calibrate_near_compaction_trigger

    llm = _provider(counts=True)
    engine = _engine(llm, exact_token_count_margin_ratio=0.1)
    engine.history.append(_message(10))
    await _calibrate_near_compaction_trigger(engine)
    assert llm.counted == []


def test_a_replaced_estimate_is_called_by_the_turns_fit(monkeypatch: Any) -> None:
    """A host that puts its own estimate_request_prompt_tokens in the module
    sizes the turn's request with it, as the reference's fit reads the name."""
    import asyncio

    asyncio.run(_replaced_estimate_turns(monkeypatch))


async def _replaced_estimate_turns(monkeypatch: Any) -> None:
    import protocore.runtime.request_budget as request_budget

    seen: list[Any] = []

    def estimate_request_prompt_tokens(request: Any, constants: Any) -> int:
        seen.append(request)
        return constants.model_context_window - constants.request_context_safety_tokens - 1

    monkeypatch.setattr(request_budget, "estimate_request_prompt_tokens", estimate_request_prompt_tokens)
    llm = _provider(counts=False)
    engine = _engine(llm)
    assert await _outcome(engine, FAR) == "completed"
    assert len(seen) == 1 and seen[0].observability is not None
    assert llm.calls[0].max_tokens == 1
    # The module's own name back in place: the next turn reads it again.
    monkeypatch.undo()
    engine.rearm()
    assert await _outcome(engine, FAR) == "completed"
    assert len(seen) == 1 and llm.calls[-1].max_tokens > 1
