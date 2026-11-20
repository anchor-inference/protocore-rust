# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A method replaced on an engine's ContextManager: taken or refused, never ignored.

The pin's turn calls ``self.context_manager.run_compaction(...)`` and the
other methods through the object, so a test that replaces one on the
instance changes what the turn does. ``force_compaction``, ``run_compaction``
and ``has_proactive_work`` are the turn's compaction: replaced, the turn
calls them on the object (``test_context_manager_host_pass.py``), and so is
``build_context``, which builds every request from what it returns
(``test_context_manager_host_build_context.py``). The native turn calls the
crate's manager for every other method; a replacement of one would be
ignored, so it is ``UnbuiltError`` instead. A manager no engine
holds is the host's plain object. The same holds for a method replaced on
the class (``ContextManager.needs_compaction = f``): the engine refuses such
a manager, and a turn refuses to open while the class of the engine's
manager has one.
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


@pytest.mark.parametrize("name", ["needs_compaction", "current_prompt_tokens"])
def test_a_method_the_turn_calls_natively_replaced_on_an_engines_manager_is_unbuilt(
    monkeypatch: pytest.MonkeyPatch, name: str
) -> None:
    manager = _engine().context_manager
    with pytest.raises(UnbuiltError, match=rf"ContextManager\.{name} replaced"):
        setattr(manager, name, lambda *_a, **_k: None)
    assert name not in manager.__dict__
    with pytest.raises(UnbuiltError):
        monkeypatch.setattr(manager, name, lambda *_a, **_k: None)


@pytest.mark.parametrize("name", ["run_compaction", "force_compaction", "has_proactive_work", "build_context"])
def test_a_pass_method_replaced_on_an_engines_manager_is_taken(
    monkeypatch: pytest.MonkeyPatch, name: str
) -> None:
    manager = _engine().context_manager
    replacement = lambda *_a, **_k: None  # noqa: E731
    monkeypatch.setattr(manager, name, replacement)
    assert getattr(manager, name) is replacement


def test_data_the_manager_reads_is_still_assigned() -> None:
    engine = _engine()
    llm = InMemoryLLMProvider()
    engine.context_manager._compaction_llm = llm
    assert engine.context_manager._compaction_llm is llm
    engine.context_manager.a_hosts_note = 1
    assert engine.context_manager.a_hosts_note == 1


def test_a_free_manager_takes_a_replacement_and_an_engine_then_refuses_another() -> None:
    manager = _manager()
    manager.needs_compaction = lambda *_a, **_k: None
    with pytest.raises(UnbuiltError, match="needs_compaction"):
        _engine().context_manager = manager
    del manager.needs_compaction
    manager.run_compaction = lambda *_a, **_k: None
    engine = _engine()
    engine.context_manager = manager
    assert engine.context_manager is manager
    with pytest.raises(UnbuiltError):
        manager.needs_compaction = lambda *_a, **_k: None
    manager.build_context = lambda *_a, **_k: None


def test_a_subclass_redefining_a_method_is_refused_by_the_engine() -> None:
    class _Custom(ContextManager):
        def needs_compaction(self, *args, **kwargs):  # type: ignore[override]
            return True

    custom = _Custom(
        rc=LoopConstants(model_context_window=4096),
        blob_store=InMemoryBlobStore(),
        compaction_llm=InMemoryLLMProvider(),
    )
    with pytest.raises(UnbuiltError, match="needs_compaction"):
        _engine().context_manager = custom


async def _turn(engine: QueryEngine) -> None:
    engine.llm.queue_response(text="hi there")
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    async for _ in engine.run(message):
        pass


@pytest.mark.parametrize("name", ["needs_compaction", "current_prompt_tokens"])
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
    monkeypatch.setattr(ContextManager, "needs_compaction", lambda *_a, **_k: None)
    with pytest.raises(UnbuiltError, match="needs_compaction"):
        await _turn(engine)


def test_a_manager_whose_class_was_patched_is_refused_by_the_engine(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager = _manager()
    monkeypatch.setattr(ContextManager, "needs_compaction", lambda *_a, **_k: None)
    with pytest.raises(UnbuiltError, match="needs_compaction"):
        _engine().context_manager = manager


async def test_the_class_restored_runs_the_turn(monkeypatch: pytest.MonkeyPatch) -> None:
    with monkeypatch.context() as m:
        m.setattr(ContextManager, "run_compaction", lambda *_a, **_k: None)
    engine = _engine()
    await _turn(engine)
    assert str(engine.state).endswith("completed")


async def test_build_context_replaced_on_the_class_opens_the_turn(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    build = ContextManager.build_context
    seen: list[str] = []

    def patched(self, **options):  # type: ignore[no-untyped-def]
        seen.append(options["history"][-1].text)
        return build(self, **options)

    engine = _engine()
    monkeypatch.setattr(ContextManager, "build_context", patched)
    await _turn(engine)
    assert seen == ["hi"]
    assert str(engine.state).endswith("completed")


def test_a_free_manager_of_a_patched_class_is_the_hosts(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(ContextManager, "has_proactive_work", lambda *_a, **_k: "patched")
    assert _manager().has_proactive_work() == "patched"
