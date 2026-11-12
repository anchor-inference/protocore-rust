# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A resume reads the host's ``time.time()`` / ``time.monotonic()``.

The reference re-anchors the run's start on ``time.monotonic()`` and
``time.time()`` (``query_engine.py:3694-3699``); a host that patches them sees
its clock in the resumed engine, in the snapshot taken after it and in the run
that follows.
"""
from __future__ import annotations

import time

import pytest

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

_RC = LoopConstants(model_context_window=4096, agent_max_seconds=150.0)


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m", rc=_RC
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def test_the_resume_re_anchors_on_the_hosts_clock(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stored = _engine().snapshot()
    stored["run_started_epoch"] = 800.0
    monkeypatch.setattr(time, "monotonic", lambda: 50.0)
    monkeypatch.setattr(time, "time", lambda: 1_000.0)
    resumed = _engine()
    await resumed.resume_from_snapshot(stored)
    assert resumed._run_started_monotonic == -150.0
    assert resumed._run_started_epoch == 800.0
    # The snapshot taken after it reads the same clock: 50 - (-150).
    assert resumed.snapshot()["run_deadline_elapsed_seconds"] == 200.0


async def test_an_unstamped_resume_is_stamped_by_the_run_on_the_hosts_clock(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stored = _engine().snapshot()
    stored["run_started_epoch"] = 0.0
    monkeypatch.setattr(time, "monotonic", lambda: 50.0)
    monkeypatch.setattr(time, "time", lambda: 1_000.0)
    resumed = _engine()
    await resumed.resume_from_snapshot(stored)
    assert resumed._run_started_monotonic == 0.0
    resumed.llm.queue_response(text="done")
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    async for _event in resumed.run(message):
        pass
    assert resumed._run_started_monotonic == 50.0
    assert resumed._run_started_epoch == 1_000.0
