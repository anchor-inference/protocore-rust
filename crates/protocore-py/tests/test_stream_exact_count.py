# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The exact token count of a request near the edge of the window.

The reference asks a provider that counts requests for the size of a
request whose estimate is within the margin of the limit, and sizes the
request by the count. The native turn does not count yet: where the
reference would ask, it refuses with ``UnbuiltError`` instead of sizing by
the estimate; everywhere else it runs as before.
"""
from __future__ import annotations

from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.types import Message, MessageRole, TextBlock


def _provider(counts: bool) -> Any:
    from protocore.tests_support.adapters import InMemoryLLMProvider

    class Counting(InMemoryLLMProvider):
        counted = 0

        async def count_request_tokens(self, request: Any) -> int:
            self.counted += 1
            return 1

    llm = Counting() if counts else InMemoryLLMProvider()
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
#: (49 152 - 1 024 - 12 288 = 35 840 tokens), and the compaction gate from
#: 90% of its trigger (39 117): a message of 28 000 words is between the two,
#: so it reaches the fit's count and not the gate's.
RC = {"exact_token_count_margin_ratio": 0.1}
NEAR = 28_000
FAR = 100


async def test_near_the_edge_a_provider_that_counts_is_refused_as_not_built() -> None:
    llm = _provider(counts=True)
    engine = _engine(llm, **RC)
    with pytest.raises(UnbuiltError, match="fit_request_to_context_measured"):
        await _outcome(engine, NEAR)
    assert llm.counted == 0 and not llm.calls


async def test_far_from_the_edge_the_turn_runs_on_the_estimate() -> None:
    llm = _provider(counts=True)
    assert await _outcome(_engine(llm, **RC), FAR) == "completed"
    assert llm.counted == 0


@pytest.mark.parametrize("words", [FAR, NEAR])
async def test_a_provider_that_does_not_count_is_sized_by_the_estimate(words: int) -> None:
    assert await _outcome(_engine(_provider(counts=False), **RC), words) == "completed"


async def test_with_counting_switched_off_nothing_is_refused() -> None:
    llm = _provider(counts=True)
    assert await _outcome(_engine(llm, exact_token_count_enabled=False, **RC), NEAR) == "completed"
