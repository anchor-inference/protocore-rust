# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``copy.copy(engine)`` makes a second engine object, as the reference's shallow copy does.

The reference's copy is an object of the same class whose attributes are the
original's objects. The native engine keeps its state in one place, so the
copy is a second object over that state: it reads what the original reads,
and the attributes a host added to the original are copied onto it.
"""
from __future__ import annotations

import asyncio
import copy

from protocore import LoopConstants, Message, MessageRole, TextBlock
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(cls: type = QueryEngine) -> QueryEngine:
    return cls(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m", rc=LoopConstants(model_context_window=32_000)
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_copy_is_an_engine_with_the_originals_objects() -> None:
    engine = _engine()
    engine.history = [Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])]
    engine.host_tag = {"k": 1}
    copied = copy.copy(engine)
    assert type(copied) is QueryEngine
    assert copied is not engine
    assert copied.config == engine.config
    assert copied.llm is engine.llm
    assert copied.events is engine.events
    assert [m.model_dump() for m in copied.history] == [m.model_dump() for m in engine.history]
    assert copied.host_tag is engine.host_tag
    assert copied.snapshot() == engine.snapshot()


def test_copy_of_a_subclass_keeps_the_class() -> None:
    class Sub(QueryEngine):
        pass

    copied = copy.copy(_engine(Sub))
    assert type(copied) is Sub


def _drive(engine: QueryEngine) -> tuple[str, list[str]]:
    async def drive() -> list[object]:
        return [e async for e in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]))]

    events = asyncio.run(drive())
    return str(engine.state), [str(getattr(e, "type", e)) for e in events]


def test_the_original_runs_after_a_copy_as_one_never_copied() -> None:
    engine = _engine()
    copy.copy(engine)
    assert _drive(engine) == _drive(_engine())


def test_pickling_a_config_fails_on_its_mappingproxy_as_the_reference_does() -> None:
    # The reference pickles the config by its fields and stops at the
    # read-only mapping of `tool_group_loads`: TypeError "cannot pickle
    # 'mappingproxy' object", for every protocol and for a deep copy. The
    # rebuild function travels by reference, so pickling gets as far.
    import pickle

    import pytest

    config = QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m")
    for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
        with pytest.raises(TypeError) as raised:
            pickle.dumps(config, protocol=protocol)
        assert type(raised.value) is TypeError
        assert str(raised.value) == "cannot pickle 'mappingproxy' object"
    with pytest.raises(TypeError) as raised:
        copy.deepcopy(config)
    assert str(raised.value) == "cannot pickle 'mappingproxy' object"
