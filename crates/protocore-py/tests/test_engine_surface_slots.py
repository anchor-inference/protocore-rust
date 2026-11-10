# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Engine attributes published by other areas over the crate's state.

The test build registers a probe slot, ``_slot_attr_probe``, over the
engine's turn count: what the attribute writes is what ``turn_count`` and
the turn read, and what the turn writes is what the attribute reads.
"""
from __future__ import annotations

import pytest

import protocore._rs as rs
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

pytestmark = pytest.mark.skipif(
    not hasattr(rs, "_slot_attr_register_twice"),
    reason="the probe slot is registered in the test build only",
)


def _engine(llm=None) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=4096),
        ),
        llm_provider=llm or InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_a_slot_reads_and_writes_the_crate_state() -> None:
    engine = _engine()
    assert engine._slot_attr_probe == 0
    engine._slot_attr_probe = 5
    assert engine.turn_count == 5
    assert "_slot_attr_probe" not in engine.__dict__
    engine.turn_count = 7
    assert engine._slot_attr_probe == 7


def test_hasattr_dir_and_del_follow_the_getter() -> None:
    engine = _engine()
    assert hasattr(engine, "_slot_attr_probe")
    assert "_slot_attr_probe" in dir(engine)
    del engine._slot_attr_probe
    assert not hasattr(engine, "_slot_attr_probe")
    assert "_slot_attr_probe" not in dir(engine)
    with pytest.raises(AttributeError):
        engine._slot_attr_probe  # noqa: B018
    engine._slot_attr_probe = 0
    assert hasattr(engine, "_slot_attr_probe")
    # Ordinary attributes are untouched by the registry.
    engine.anything_else = 1
    assert engine.anything_else == 1 and "anything_else" in dir(engine)


def test_a_second_registration_of_a_name_is_refused() -> None:
    with pytest.raises(RuntimeError, match="registered by area engine-surface and again by area another-area"):
        rs._slot_attr_register_twice()


async def test_what_the_turn_writes_the_slot_reads() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    engine = _engine(llm)
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    async for _event in engine.run(message):
        pass
    assert engine.turn_count == 1
    assert engine._slot_attr_probe == 1
