# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The engine's record of what the store holds and of what the run waits for,
read and written from Python over the native engine's own state.

* ``persisted_history_marker`` is weak references to the history's message
  objects; a message the history let go of is not kept alive by it.
* the session-state notice is raised and lowered, and a re-arm-free engine
  keeps it until told.
* ``mark_pending_approval`` / ``mark_awaiting_answer`` park typed waits that
  ``pending_interrupts`` and a snapshot both see; a second park of the same
  call keeps the identity the host was handed.
* ``snapshot()`` outside a drive reads the chain's rung and the pool's
  unfinished commands off the host's objects.
"""
from __future__ import annotations

import gc
from types import SimpleNamespace

from protocore.contracts.interrupt import InterruptKind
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


def _engine(**kwargs: object) -> QueryEngine:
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
        **kwargs,  # type: ignore[arg-type]
    )


def _msg(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


def test_the_marker_names_the_history_objects_and_lets_them_go() -> None:
    engine = _engine()
    assert engine.persisted_history_marker is None
    engine.history.extend([_msg("one"), _msg("two")])
    engine.note_history_persisted(tuple(engine.history))
    marker = engine.persisted_history_marker
    assert [ref() for ref in marker] == list(engine.history)
    assert all(ref() is m for ref, m in zip(marker, engine.history))
    engine.history.clear()
    gc.collect()
    assert all(ref() is None for ref in marker)
    epoch = engine.persisted_history_epoch
    engine.forget_persisted_history()
    assert engine.persisted_history_marker is None
    assert engine.persisted_history_epoch == epoch + 1


def test_the_session_state_notice_is_raised_and_lowered() -> None:
    engine = _engine()
    assert engine.session_state_changed is False
    engine.note_session_state_changed()
    assert engine.session_state_changed is True
    assert engine._session_state_dirty is True
    engine.note_session_state_persisted()
    assert engine.session_state_changed is False


def test_parked_waits_are_the_engines_and_keep_their_identity() -> None:
    engine = _engine()
    first = engine.mark_pending_approval("call-1", tool_name="shell", payload={"a": 1})
    again = engine.mark_pending_approval("call-1", tool_name="shell")
    assert again.interrupt_id == first.interrupt_id
    question = engine.mark_awaiting_answer("call-2", tool_name="ask_user")
    assert question.kind is InterruptKind.question
    assert [i.tool_call_id for i in engine.pending_interrupts] == ["call-1", "call-2"]
    assert engine.pending_approval_tool_call_id() == "call-1"
    assert [i["tool_call_id"] for i in engine.snapshot()["pending_interrupts"]] == [
        "call-1",
        "call-2",
    ]
    engine.clear_pending_approval("call-1")
    engine.release_interrupt(question.interrupt_id)
    assert engine.pending_interrupts == ()
    assert engine.pending_approval_tool_call_id() is None


class _Chain:
    def current_model_name(self) -> str:
        return "rung-2"

    def current(self) -> object:
        return InMemoryLLMProvider()

    async def advance(self, *, reason: str) -> bool:
        return False


class _Pool:
    def list(self, session_id: str) -> list[object]:
        assert session_id == "s"
        return [
            SimpleNamespace(id="b", status="running"),
            SimpleNamespace(id="a", status="running"),
            SimpleNamespace(id="c", status="succeeded"),
        ]


def test_a_snapshot_outside_a_drive_reads_the_hosts_chain_and_pool() -> None:
    engine = _engine(provider_chain=_Chain(), background_pool=_Pool())
    snapshot = engine.snapshot()
    assert snapshot["provider_chain_model_name"] == "rung-2"
    assert snapshot["background_task_ids"] == ["a", "b"]


def test_live_controls_read_the_run_mode_the_host_config_holds_now() -> None:
    import pytest

    engine = _engine()
    # A host that changes the frozen config in place, as the reference reads it.
    object.__setattr__(engine.config, "run_mode", "deep")
    with pytest.raises(ValueError, match="deep_requires_thinking"):
        engine.apply_live_controls(thinking_enabled=False)


def test_a_wait_whose_expiry_is_past_64_bits_is_refused_and_not_parked() -> None:
    # The pin's expiry is a Python int; a parked interrupt of the crate holds
    # 64 bits, so an expiry past them is refused loudly, never wrapped.
    import pytest

    from protocore._rs import UnbuiltError

    engine = QueryEngine(
        config=QueryEngineConfig(run_id="run-1", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=4096,
                                                  pending_interrupt_ttl_seconds=2**62)),
        llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore(),
    )
    with pytest.raises(UnbuiltError, match=r"expires past 64 bits"):
        engine.mark_pending_approval("call-1", tool_name="shell")
    assert engine.pending_interrupts == ()
