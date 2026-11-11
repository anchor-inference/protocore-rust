# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A method replaced on an engine's ContextManager is refused, loudly.

The pin's turn calls ``self.context_manager.run_compaction(...)`` and the
other methods through the object, so a test that replaces one on the
instance changes what the turn does. The native turn calls the crate's
manager directly; a replacement would be ignored, so it is ``UnbuiltError``
instead. A manager no engine holds is the host's plain object. The same
holds for a method replaced on the class (``ContextManager.run_compaction =
f``): the engine refuses such a manager, and a turn refuses to open while the
class of the engine's manager has one.
"""
from __future__ import annotations

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.context.manager import ContextManager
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
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=4096),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _manager() -> ContextManager:
    return ContextManager(
        rc=LoopConstants(model_context_window=4096),
        blob_store=InMemoryBlobStore(),
        compaction_llm=InMemoryLLMProvider(),
    )


@pytest.mark.parametrize(
    "name", ["run_compaction", "force_compaction", "has_proactive_work", "needs_compaction"]
)
def test_a_method_replaced_on_an_engines_manager_is_unbuilt(
    monkeypatch: pytest.MonkeyPatch, name: str
) -> None:
    manager = _engine().context_manager
    with pytest.raises(UnbuiltError, match=rf"ContextManager\.{name} replaced"):
        setattr(manager, name, lambda *_a, **_k: None)
    assert name not in manager.__dict__
    with pytest.raises(UnbuiltError):
        monkeypatch.setattr(manager, name, lambda *_a, **_k: None)


def test_data_the_manager_reads_is_still_assigned() -> None:
    engine = _engine()
    llm = InMemoryLLMProvider()
    engine.context_manager._compaction_llm = llm
    assert engine.context_manager._compaction_llm is llm
    engine.context_manager.a_hosts_note = 1
    assert engine.context_manager.a_hosts_note == 1


def test_a_free_manager_takes_a_replacement_and_an_engine_then_refuses_it() -> None:
    manager = _manager()
    manager.run_compaction = lambda *_a, **_k: None
    with pytest.raises(UnbuiltError, match="run_compaction"):
        _engine().context_manager = manager
    del manager.run_compaction
    engine = _engine()
    engine.context_manager = manager
    assert engine.context_manager is manager
    with pytest.raises(UnbuiltError):
        manager.has_proactive_work = lambda *_a, **_k: True


def test_a_subclass_redefining_a_method_is_refused_by_the_engine() -> None:
    class _Custom(ContextManager):
        def has_proactive_work(self, *args, **kwargs):  # type: ignore[override]
            return True

    custom = _Custom(
        rc=LoopConstants(model_context_window=4096),
        blob_store=InMemoryBlobStore(),
        compaction_llm=InMemoryLLMProvider(),
    )
    with pytest.raises(UnbuiltError, match="has_proactive_work"):
        _engine().context_manager = custom


async def _turn(engine: QueryEngine) -> None:
    engine.llm.queue_response(text="hi there")
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    async for _ in engine.run(message):
        pass


@pytest.mark.parametrize("name", ["run_compaction", "has_proactive_work"])
async def test_a_method_replaced_on_the_class_refuses_the_turn(
    monkeypatch: pytest.MonkeyPatch, name: str
) -> None:
    engine = _engine()
    monkeypatch.setattr(ContextManager, name, lambda *_a, **_k: None)
    with pytest.raises(UnbuiltError, match=rf"ContextManager\.{name} replaced"):
        await _turn(engine)


async def test_a_class_replacement_after_the_manager_was_made_refuses_the_turn(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    engine = _engine()
    assert isinstance(engine.context_manager, ContextManager)
    monkeypatch.setattr(ContextManager, "run_compaction", lambda *_a, **_k: None)
    with pytest.raises(UnbuiltError, match="run_compaction"):
        await _turn(engine)


def test_a_manager_whose_class_was_patched_is_refused_by_the_engine(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager = _manager()
    monkeypatch.setattr(ContextManager, "force_compaction", lambda *_a, **_k: None)
    with pytest.raises(UnbuiltError, match="force_compaction"):
        _engine().context_manager = manager


async def test_the_class_restored_runs_the_turn(monkeypatch: pytest.MonkeyPatch) -> None:
    with monkeypatch.context() as m:
        m.setattr(ContextManager, "run_compaction", lambda *_a, **_k: None)
    engine = _engine()
    await _turn(engine)
    assert str(engine.state).endswith("completed")


def test_a_free_manager_of_a_patched_class_is_the_hosts(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(ContextManager, "has_proactive_work", lambda *_a, **_k: "patched")
    assert _manager().has_proactive_work() == "patched"
