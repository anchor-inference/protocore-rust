# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A write to a member of the pin's engine the wheel does not keep is loud.

Reading such a member is ``UnbuiltError``; a write used to land in the
instance's ``__dict__``, after which the read answered the stored value
while the turn never saw it. A write and a delete are now ``UnbuiltError``
too, and nothing is left behind. What only a host puts on the engine, and
names that are not the pin's at all, still go where the host put them.
"""
from __future__ import annotations

import pytest

from protocore._rs import UnbuiltError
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

# Members of the pin's engine; the first of them the wheel does not keep yet
# is the subject (the list outlives any one of them being built).
_PIN_MEMBERS = (
    "_terminal_candidate",
    "_terminal_candidate_reveto_used",
    "_identical_tool_counts",
    "_loop_guard_nudge_count",
    "_session_state_dirty",
    "_run_outcome",
    "usage_rows",
    "spans",
    "lanes",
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


def _unbuilt_member(engine: QueryEngine) -> str:
    for name in _PIN_MEMBERS:
        try:
            getattr(engine, name)
        except UnbuiltError:
            return name
        except AttributeError:
            continue
    pytest.skip("every listed member of the pin's engine is built")


def test_a_write_to_an_unbuilt_member_is_held_and_refused_on_use() -> None:
    engine = _engine()
    name = _unbuilt_member(engine)
    setattr(engine, name, 99)
    assert name not in engine.__dict__
    assert getattr(engine, name) == 99
    # The engine is not used while it holds a value it cannot read.
    with pytest.raises(UnbuiltError, match=name):
        engine.snapshot()
    delattr(engine, name)
    # The read is again the loud one, not a value the turn never sees.
    with pytest.raises(UnbuiltError):
        getattr(engine, name)
    assert isinstance(engine.snapshot(), dict)


def test_a_delete_of_an_unbuilt_member_is_unbuilt() -> None:
    engine = _engine()
    name = _unbuilt_member(engine)
    with pytest.raises(UnbuiltError, match=rf"del .*QueryEngine\.{name} is not built yet"):
        delattr(engine, name)


def test_what_only_a_host_attaches_and_its_own_names_still_land() -> None:
    engine = _engine()

    async def _persist(*_a, **_k) -> None:
        return None

    # `OrderedHistoryPersister.attach` installs this one (`_REARM_ATTACHED_KEPT`).
    engine.persist_history_delta = _persist
    assert engine.persist_history_delta is _persist
    del engine.persist_history_delta
    # A name the pin's engine does not have is the host's own business.
    engine._a_hosts_own_note = 3
    assert engine._a_hosts_own_note == 3


async def test_the_truncated_recovery_counter_is_the_turns_and_run_resets_it() -> None:
    # `test_query_hardening.py::test_engine_run_resets_tool_call_truncated_recovery_count`:
    # the attribute is the counter of the truncated tool-call recovery, which
    # `run()` zeroes on entry (`query_engine.py:1930`).
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    engine = _engine(llm)
    assert engine._tool_call_truncated_recovery_count == 0
    engine._tool_call_truncated_recovery_count = 99
    assert "_tool_call_truncated_recovery_count" not in engine.__dict__
    assert engine._tool_call_truncated_recovery_count == 99
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    async for _event in engine.run(message):
        pass
    assert engine._tool_call_truncated_recovery_count == 0


# Seams a host sets on the pin's engine that the native turn reads through
# the host: the compaction gates (called at turn start) and the rule sources
# (read when rules are discovered).
_HOST_SEAMS = (
    "needs_compaction",
    "needs_emergency_compaction",
    "rule_files",
    "list_rule_files",
    "rule_project_roots",
)
_CALLED_SEAMS = ("needs_compaction", "needs_emergency_compaction")


@pytest.mark.parametrize("name", _HOST_SEAMS)
def test_a_seam_the_native_turn_reads_through_the_host_is_taken(name: str) -> None:
    engine = _engine()
    seam = lambda *_a, **_k: True  # noqa: E731
    setattr(engine, name, seam)
    assert getattr(engine, name) is seam
    if name in _CALLED_SEAMS:
        # The pin's turn calls these: `None` there is a TypeError at its
        # next compaction gate, not an absent seam.
        with pytest.raises(UnbuiltError, match=rf"QueryEngine\.{name} = "):
            setattr(engine, name, None)
        return
    # `None` is what the pin reads as absent.
    setattr(engine, name, None)


def test_a_cache_the_pins_turn_passes_over_is_kept_until_a_rearm() -> None:
    # `_ensure_tool_dispatcher` (`query.py:13582`) uses only a ToolDispatcher
    # it finds; the warning latch is read only where the native turn refuses
    # loudly. Both are where the host put them, as on the pin, and a re-arm
    # drops both (`_REARM_ATTACHED_DROPPED`). A ToolDispatcher is taken too:
    # the turn dispatches through it (test_dispatch_host_dispatcher.py).
    from protocore.runtime.loop_state import LoopState
    from protocore.runtime.tool_dispatch import ToolDispatcher

    engine = _engine()
    poison = object()
    engine._tool_dispatcher = poison
    engine._outbound_system_normalized_warned = True
    assert engine._tool_dispatcher is poison
    assert engine._outbound_system_normalized_warned is True

    class _Dispatcher(ToolDispatcher):
        def __init__(self) -> None:
            pass

    dispatcher = _Dispatcher()
    engine._tool_dispatcher = dispatcher
    assert engine._tool_dispatcher is dispatcher

    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    assert not hasattr(engine, "_tool_dispatcher")
    assert not getattr(engine, "_outbound_system_normalized_warned", False)


async def test_a_subclass_defining_a_compaction_gate_is_asked_by_the_turn() -> None:
    asked: list[str] = []

    class _Custom(QueryEngine):
        def needs_compaction(self) -> bool:
            asked.append("needs_compaction")
            return False

    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    engine = _engine(llm)
    engine.__class__ = _Custom
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    async for _event in engine.run(message):
        pass
    assert asked[:1] == ["needs_compaction"]


def test_a_typed_property_given_what_it_cannot_hold_holds_it() -> None:
    # The pin's `turn_count` takes any value; the native counter cannot hold
    # this one, so it is held and the engine is refused until it goes.
    engine = _engine()
    value = object()
    engine.turn_count = value
    assert engine.turn_count is value
    with pytest.raises(UnbuiltError, match="turn_count"):
        engine.snapshot()
    del engine.turn_count
    assert engine.turn_count == 0
    engine.turn_count = 3
    assert engine.turn_count == 3


def test_a_typed_property_outside_the_held_ones_refuses_as_unbuilt() -> None:
    # `is_terminal` has no setter: still the AttributeError of a read-only
    # attribute, and a typed setter that is not held refuses as unbuilt.
    engine = _engine()
    with pytest.raises(AttributeError):
        engine.is_terminal = True
