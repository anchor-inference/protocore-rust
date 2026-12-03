# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A compaction pass of the native context manager over a summariser of the host.

The summariser is the host's coroutine; the manager calls it the way the
compaction tiers do: each call of a batch is a task of the host made on the
loop's thread, so the calls of one batch wait side by side, at most
``compaction_summariser_parallelism`` at once, and
``compaction_summary_timeout_seconds`` cancels a call that does not answer.
"""
from __future__ import annotations

import asyncio
import time

import pytest

from protocore.contracts.llm import LLMRequest, LLMResponse
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.context.compaction import CompactionState
from protocore.runtime.context.manager import ContextManager
from protocore.tests_support.adapters import InMemoryBlobStore, InMemoryLLMProvider


class _Summariser(InMemoryLLMProvider):
    """Answers after ``delay`` seconds, or never; keeps the most calls in flight."""

    def __init__(self, delay: float, *, silent: bool = False) -> None:
        super().__init__()
        self.delay = delay
        self.silent = silent
        self.in_flight = 0
        self.most = 0
        self.tasks: set[asyncio.Task] = set()
        self.cancelled = 0

    async def complete_text(self, request: LLMRequest) -> LLMResponse:
        self.tasks.add(asyncio.current_task())
        self.in_flight += 1
        self.most = max(self.most, self.in_flight)
        try:
            if self.silent:
                await asyncio.Event().wait()
            await asyncio.sleep(self.delay)
        except asyncio.CancelledError:
            self.cancelled += 1
            raise
        finally:
            self.in_flight -= 1
        self.queue_response(text="## Progress\ncondensed")
        return await super().complete_text(request)


def _history(rounds: int) -> list[Message]:
    history = [Message(role=MessageRole.user, content_blocks=[TextBlock(text="the task")])]
    for i in range(rounds):
        history.append(
            Message(role=MessageRole.assistant, content_blocks=[TextBlock(text=f"step {i} " * 2_000)])
        )
        history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"go on {i}")]))
    return history


def _rc(**overrides: object) -> LoopConstants:
    return LoopConstants(
        model_context_window=65_536,
        compaction_keep_recent_turns=1,
        compaction_summary_min_unit_tokens=10,
        compaction_summary_group_max_tokens=0,
        **overrides,
    )


async def _timed_pass(delay: float, parallelism: int) -> tuple[_Summariser, object, float]:
    llm = _Summariser(delay)
    manager = ContextManager(
        rc=_rc(compaction_summariser_parallelism=parallelism),
        blob_store=InMemoryBlobStore(),
        compaction_llm=llm,
    )
    history = _history(6)
    started = time.monotonic()
    attempt = await manager.force_compaction(
        history=history, compaction_state=CompactionState(), tenant_id="t", model_name="m"
    )
    return llm, attempt, time.monotonic() - started


@pytest.mark.asyncio
@pytest.mark.parametrize("parallelism", [1, 3])
async def test_the_calls_of_a_batch_wait_side_by_side_up_to_the_bound(parallelism: int) -> None:
    # The same pass with a summariser that answers at once is what the pass
    # costs besides the waiting; a debug build spends most of a second there.
    _, _, own = await _timed_pass(0.0, parallelism)
    llm, attempt, elapsed = await _timed_pass(0.2, parallelism)
    attempted = attempt.tier2.units_attempted
    assert attempted >= 3
    assert llm.most == min(parallelism, attempted)
    # One task of the host per call, none of them the awaiting task.
    assert len(llm.tasks) == attempted
    assert asyncio.current_task() not in llm.tasks
    batches = -(-attempted // parallelism)
    assert elapsed < own + batches * 0.2 + 0.5


@pytest.mark.asyncio
async def test_a_silent_summariser_is_cut_off_by_the_constants_deadline() -> None:
    llm = _Summariser(0.0, silent=True)
    manager = ContextManager(
        rc=_rc(compaction_summary_timeout_seconds=0.3, compaction_summariser_parallelism=4),
        blob_store=InMemoryBlobStore(),
        compaction_llm=llm,
    )
    state = CompactionState()
    started = time.monotonic()
    attempt = await asyncio.wait_for(
        manager.run_compaction(history=_history(3), compaction_state=state, tenant_id="t", model_name="m"),
        timeout=10,
    )
    elapsed = time.monotonic() - started
    assert attempt.tier2.failures.get("timeout") == attempt.tier2.units_attempted > 0
    # Every call of the batch timed out at once, and each was cancelled.
    assert elapsed < 2.0
    assert llm.cancelled == attempt.tier2.units_attempted
    # Below the trigger the floor does not run: a pass that freed nothing is
    # charged once, and reported as unchanged (not as below the trigger).
    assert attempt.outcome == "unchanged"
    assert state.retry_count == 1


@pytest.mark.asyncio
async def test_the_pass_writes_the_history_and_the_state_back_in_place() -> None:
    llm = _Summariser(0.0)
    manager = ContextManager(rc=_rc(), blob_store=InMemoryBlobStore(), compaction_llm=llm)
    history = _history(4)
    kept = history[-1]
    state = CompactionState()
    refs = state.blob_refs_created
    ids = state.summarised_turn_ids
    attempt = await manager.force_compaction(
        history=history, compaction_state=state, tenant_id="t", model_name="m"
    )
    assert attempt.tokens_after < attempt.tokens_before
    assert history[-1] is kept
    # Tier 2 assigns the state new id and census objects, as the pin's does;
    # the list of blob references is extended where it is.
    assert state.summarised_turn_ids is not ids and state.summarised_turn_ids
    assert state.blob_refs_created is refs


@pytest.mark.asyncio
async def test_the_summariser_may_be_replaced_between_passes() -> None:
    manager = ContextManager(rc=_rc(), blob_store=InMemoryBlobStore(), compaction_llm=None)
    assert manager._compaction_llm is None
    attempt = await manager.force_compaction(
        history=_history(4), compaction_state=CompactionState(), tenant_id="t", model_name="m"
    )
    assert attempt.tier2 is None
    llm = _Summariser(0.0)
    manager._compaction_llm = llm
    assert manager._compaction_llm is llm
    attempt = await manager.force_compaction(
        history=_history(4), compaction_state=CompactionState(), tenant_id="t", model_name="m"
    )
    assert attempt.tier2 is not None and attempt.tier2.turns_summarised > 0
