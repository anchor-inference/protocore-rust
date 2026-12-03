# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A tier function the host put in the place of the manager's own.

The pin's manager looks the four tier functions up in its module at every
call, so ``monkeypatch.setattr("protocore.runtime.context.manager.run_floor",
...)`` changes what a pass does. The native pass does the same: it calls the
host's function with the arguments the pin passes (keyword for keyword), takes
what it raises as the pass takes a tier's error, and does not carry one that
returns.
"""
from __future__ import annotations

import pytest

from protocore.contracts.llm import LLMRequest, LLMResponse
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.context import manager as manager_module
from protocore.runtime.context.compaction import CompactionExhaustedError, CompactionState
from protocore.runtime.context.manager import ContextManager
from protocore.tests_support.adapters import InMemoryBlobStore, InMemoryLLMProvider
from protocore._rs import UnbuiltError


class _Silent(InMemoryLLMProvider):
    async def complete_text(self, request: LLMRequest) -> LLMResponse:
        raise RuntimeError("no summariser")


def _manager(**overrides: object) -> ContextManager:
    rc = LoopConstants(**{"model_context_window": 65_536, **overrides})
    return ContextManager(rc=rc, blob_store=InMemoryBlobStore(), compaction_llm=_Silent())


def _long_history() -> list[Message]:
    history = [Message(role=MessageRole.user, content_blocks=[TextBlock(text="THE TASK")])]
    for i in range(8):
        history.append(
            Message(role=MessageRole.assistant, content_blocks=[TextBlock(text=f"step {i} " * 800)])
        )
        history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"go on {i}")]))
    return history


def _history() -> list[Message]:
    history = [Message(role=MessageRole.user, content_blocks=[TextBlock(text="THE TASK " * 50)])]
    history.append(Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="working")]))
    return history


async def _force(manager: ContextManager, history: list[Message], state: CompactionState):
    return await manager.force_compaction(
        history=history, compaction_state=state, tenant_id="t", model_name="m", reactive=True
    )


@pytest.mark.asyncio
async def test_a_replaced_tier_that_raises_is_a_tier_that_failed(monkeypatch) -> None:
    seen: list[dict] = []

    async def tier1_raises(**kwargs: object) -> None:
        seen.append(kwargs)
        raise RuntimeError("blob store unavailable")

    monkeypatch.setattr(manager_module, "run_tier1_truncation", tier1_raises)
    manager = _manager(compaction_failed_max_retries=2)
    state = CompactionState()
    history = _history()

    await _force(manager, history, state)

    assert state.reactive_retry_count == 1
    # The keywords of the pin's call, and the caller's own objects.
    assert len(seen) == 1
    call = seen[0]
    assert call["history"] is history
    assert call["tenant_id"] == "t"
    assert call["rc"] is manager._rc
    assert call["blob_store"] is manager._blob_store
    assert call["mask_by_age"] is True
    assert set(call) == {
        "history", "blob_store", "tenant_id", "rc", "truncation_threshold_tokens",
        "keep_recent_turns", "protect_tail_from_index", "mask_by_age",
        "free_target_tokens", "ledger",
    }


@pytest.mark.asyncio
async def test_the_floor_is_called_with_the_history_and_the_constants_positionally(monkeypatch) -> None:
    calls: list[tuple] = []

    async def floor_raises(*args: object, **kwargs: object) -> None:
        calls.append((args, kwargs))
        raise RuntimeError("no floor")

    monkeypatch.setattr(manager_module, "run_floor", floor_raises)
    manager = _manager(compaction_failed_max_retries=1, model_context_window=8_192)
    state = CompactionState()
    history = _long_history()

    await _force(manager, history, state)

    (args, kwargs), = calls
    assert args[0] is history and args[1] is manager._rc
    assert set(kwargs) == {
        "free_target_tokens", "keep_recent_turns", "protect_tail_from_index",
        "compact_seeded_history", "seeds_first_keep_turns", "seeded_answers_budget_tokens", "ledger", "roles",
        "blob_store", "tenant_id",
    }


@pytest.mark.asyncio
async def test_undoing_the_replacement_gives_the_native_tier_back(monkeypatch) -> None:
    async def tier1_raises(**_: object) -> None:
        raise RuntimeError("down")

    manager = _manager(compaction_failed_max_retries=2)
    with monkeypatch.context() as patch:
        patch.setattr(manager_module, "run_tier1_truncation", tier1_raises)
        state = CompactionState()
        await _force(manager, _history(), state)
        assert state.reactive_retry_count == 1

    state = CompactionState()
    await _force(manager, _history(), state)
    assert state.reactive_retry_count == 0


@pytest.mark.asyncio
async def test_a_replacement_that_returns_is_not_carried_silently(monkeypatch) -> None:
    async def returns(**_: object) -> object:
        return None

    monkeypatch.setattr(manager_module, "run_tier1_truncation", returns)
    manager = _manager()

    with pytest.raises(UnbuiltError, match="replaced by a function that returned"):
        await _force(manager, _history(), CompactionState())


@pytest.mark.asyncio
async def test_a_replaced_floor_and_tier_one_exhaust_the_budget(monkeypatch) -> None:
    async def raises(*_: object, **__: object) -> None:
        raise RuntimeError("down")

    monkeypatch.setattr(manager_module, "run_tier1_truncation", raises)
    monkeypatch.setattr(manager_module, "run_floor", raises)
    manager = _manager(compaction_failed_max_retries=1)
    state = CompactionState()
    history = _history()

    await _force(manager, history, state)
    with pytest.raises(CompactionExhaustedError):
        await _force(manager, history, state)
