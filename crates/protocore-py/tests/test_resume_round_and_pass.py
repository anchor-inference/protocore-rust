# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``_this_round_messages`` / ``_run_produced_output`` over a host's history, and
``_run_compaction`` as an async generator of the crate's pass."""
from __future__ import annotations

import inspect
from types import SimpleNamespace

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import (
    SYNTHETIC_RECOVERY_METADATA_KEY,
    Message,
    MessageRole,
    TextBlock,
)
from protocore.runtime.events import EventType
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query import _run_compaction, _run_produced_output, _this_round_messages
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _say(role: MessageRole, text: str, **metadata: object) -> Message:
    return Message(role=role, content_blocks=[TextBlock(text=text)], metadata=dict(metadata))


def test_the_round_starts_after_the_last_caller_message() -> None:
    answer = _say(MessageRole.assistant, "done")
    nudge = _say(MessageRole.user, "finish", **{SYNTHETIC_RECOVERY_METADATA_KEY: "nudge"})
    engine = SimpleNamespace(history=[_say(MessageRole.user, "old"), _say(MessageRole.user, "task"), answer, nudge])
    round_ = _this_round_messages(engine)
    assert round_ == [answer, nudge] and round_[0] is answer
    assert _run_produced_output(engine) is True
    assert _run_produced_output(SimpleNamespace(history=[_say(MessageRole.user, "task")])) is False


@pytest.mark.asyncio
async def test_a_pass_is_an_async_generator_of_its_events() -> None:
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=65_536, compaction_keep_recent_turns=1),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.history.append(_say(MessageRole.user, "go"))
    engine.state = LoopState.RUNNING
    gen = _run_compaction(engine, force=True, reason="routine")
    assert inspect.isasyncgen(gen)
    events = [e async for e in gen]
    # Nothing a pass may touch: the pass is not opened, and nothing failed.
    assert not [e for e in events if e.type is EventType.ERROR]
    assert engine.state is LoopState.RUNNING
