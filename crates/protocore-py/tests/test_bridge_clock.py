# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native turn's monotonic clock is ``time.monotonic()``'s: the run
start it stamps reads on the host's base, and a start the host stamps is
measured against the same clock (the wall-clock deadline)."""

from __future__ import annotations

import time

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(**rc) -> tuple[QueryEngine, InMemoryLLMProvider]:
    llm = InMemoryLLMProvider()
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="bench-key",
            rc=LoopConstants(**rc),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    return engine, llm


def _user() -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])


async def test_the_run_start_the_turn_stamps_is_on_the_hosts_monotonic_clock() -> None:
    engine, llm = _engine()
    llm.queue_response(text="hi")
    before = time.monotonic()
    [event async for event in engine.run(_user())]
    after = time.monotonic()
    assert before <= engine._run_started_monotonic <= after


async def test_a_run_start_the_host_stamped_long_ago_meets_the_deadline() -> None:
    engine, llm = _engine(agent_max_seconds=1.0, agent_deadline_finalize_slack_seconds=0.0)
    llm.queue_response(text="the answer")
    engine._run_started_monotonic = time.monotonic() - 60.0
    events = [event async for event in engine.run(_user())]
    causes = {
        e.payload.get("soft_stop_cause")
        for e in events
        if e.type.value == "state_changed" and e.payload.get("reason") == "soft_stop_notified"
    }
    assert causes == {"deadline"}
