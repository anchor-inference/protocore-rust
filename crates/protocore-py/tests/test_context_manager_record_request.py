# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The ``record_request`` a turn hands a replaced manager pass.

The reference's turn hands ``run_compaction`` / ``force_compaction`` its
``_record_summariser_request`` coroutine function (``query.py:3000``); a host
manager that records or wraps the summariser's requests awaits it. The turn
reaches a host's manager only without a request manifest sink, where the
recorder records nothing - so it is a coroutine function that does nothing,
never ``None``.
"""
from __future__ import annotations

import inspect
from typing import Any

import pytest

from protocore.contracts.llm import LLMRequest
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.context.compaction import CompactionAttempt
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
@pytest.mark.parametrize("force", [True, False])
async def test_a_replaced_pass_is_handed_a_recorder_it_can_await(force: bool) -> None:
    engine = _engine()
    seen: dict[str, Any] = {}

    async def _pass(**kwargs: Any) -> CompactionAttempt:
        seen.update(kwargs)
        recorder = kwargs["record_request"]
        seen["recorded"] = await recorder(LLMRequest(model="m", messages=[]))
        return CompactionAttempt(tokens_before=10, tokens_after=4)

    if force:
        engine.context_manager.force_compaction = _pass  # type: ignore[method-assign]
    else:
        engine.context_manager.run_compaction = _pass  # type: ignore[method-assign]
    engine.context_manager.has_proactive_work = lambda *_a, **_k: True  # type: ignore[method-assign]
    [e async for e in _run_compaction(engine, force=force)]

    assert inspect.iscoroutinefunction(seen["record_request"])
    assert seen["recorded"] is None
