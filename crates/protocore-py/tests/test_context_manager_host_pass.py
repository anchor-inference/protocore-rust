# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A turn's compaction goes through the host's manager when the host replaced it.

``force_compaction`` / ``run_compaction`` / ``has_proactive_work`` replaced on
the engine's manager, or a tier of ``protocore.runtime.context.manager``
replaced, are what the turn calls - with the pin's keywords, over the
engine's own history and compaction state - and what it gets back is the
pass's outcome. Nothing replaced, the turn never leaves the crate.
"""
from __future__ import annotations

from typing import Any

import pytest

import protocore.runtime.context.manager as manager_module
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.context.compaction import CompactionAttempt, CompactionExhaustedError
from protocore.runtime.events import EventType
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query import _proactive_pass_is_idle, _run_compaction
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine() -> QueryEngine:
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=65_536, compaction_keep_recent_turns=1),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        compaction_provider=InMemoryLLMProvider(),
    )
    engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")]))
    engine.transition_to(LoopState.RUNNING)
    return engine


@pytest.mark.asyncio
async def test_a_replaced_pass_is_called_with_the_pins_keywords() -> None:
    engine = _engine()
    seen: dict[str, Any] = {}

    async def _record(**kwargs: Any) -> CompactionAttempt:
        seen.update(kwargs)
        return CompactionAttempt(tokens_before=10, tokens_after=4)

    engine.context_manager.force_compaction = _record  # type: ignore[method-assign]
    engine.context_manager.has_proactive_work = lambda *_a, **_k: True  # type: ignore[method-assign]
    events = [e async for e in _run_compaction(engine, force=True)]

    assert seen["history"] is engine.history or list(seen["history"]) == list(engine.history)
    assert seen["model_name"] == "m"
    assert seen["tenant_id"] == "t"
    assert seen["llm_tiers"] is True
    assert seen["observability"].call_category == "compaction"
    completed = [e for e in events if e.type is EventType.COMPACTION_COMPLETED]
    assert completed and completed[0].payload["tokens_before"] == 10
    assert engine.state is LoopState.RUNNING


@pytest.mark.asyncio
async def test_an_exhausted_replacement_is_the_passes_exhaustion() -> None:
    engine = _engine()

    async def _exhaust(**_: Any) -> CompactionAttempt:
        raise CompactionExhaustedError("no room")

    engine.context_manager.run_compaction = _exhaust  # type: ignore[method-assign]
    engine.context_manager.has_proactive_work = lambda *_a, **_k: True  # type: ignore[method-assign]
    events = [e async for e in _run_compaction(engine)]
    assert not [e for e in events if e.type is EventType.COMPACTION_COMPLETED]


def test_a_replaced_probe_is_asked_once_per_history() -> None:
    engine = _engine()
    asked: list[bool] = []

    def _probe(*_a: Any, **kwargs: Any) -> bool:
        asked.append(kwargs["force"])
        return False

    engine.context_manager.has_proactive_work = _probe  # type: ignore[method-assign]
    for _ in range(2):
        assert _proactive_pass_is_idle(
            engine, force=True, protect_tail_from_index=None, llm_tiers=True
        )
    assert asked == [True]


@pytest.mark.asyncio
async def test_a_replaced_tier_reaches_a_turns_pass(monkeypatch: pytest.MonkeyPatch) -> None:
    engine = _engine()
    called: list[str] = []

    async def _floor(*_a: Any, **_k: Any) -> None:
        called.append("tier1")
        raise RuntimeError("tier 1 unavailable")

    monkeypatch.setattr(manager_module, "run_tier1_truncation", _floor)
    for i in range(6):
        role = MessageRole.user if i % 2 == 0 else MessageRole.assistant
        engine.history.append(
            Message(role=role, content_blocks=[TextBlock(text=f"turn {i} " + "word " * 3_000)])
        )
    engine.context_manager.has_proactive_work = lambda *_a, **_k: True  # type: ignore[method-assign]
    [e async for e in _run_compaction(engine, force=True)]
    assert called == ["tier1"]
