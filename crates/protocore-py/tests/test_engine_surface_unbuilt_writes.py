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


def test_a_write_to_an_unbuilt_member_is_unbuilt_and_leaves_nothing() -> None:
    engine = _engine()
    name = _unbuilt_member(engine)
    with pytest.raises(UnbuiltError, match=rf"QueryEngine\.{name} = int is not built yet"):
        setattr(engine, name, 99)
    assert name not in engine.__dict__
    # The read is still the loud one, not a value the turn never sees.
    with pytest.raises(UnbuiltError):
        getattr(engine, name)


def test_a_delete_of_an_unbuilt_member_is_unbuilt() -> None:
    engine = _engine()
    name = _unbuilt_member(engine)
    with pytest.raises(UnbuiltError, match=rf"del .*QueryEngine\.{name} is not built yet"):
        delattr(engine, name)


def test_what_only_a_host_attaches_and_its_own_names_still_land() -> None:
    engine = _engine()
    # The prose gate's latches are read off the instance by the binding.
    engine._finalize_prose_gate_used = True
    assert engine.__dict__["_finalize_prose_gate_used"] is True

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
