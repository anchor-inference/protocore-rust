# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The resume's refusal class, and the tree allowances the host puts on
``run_state``.

* A stored ``AWAITING`` with no pending interrupt is refused with
  ``UnwitnessedAwaitError``, after the history and state were assigned, as
  the reference does.
* ``run_state.run_work_ledger`` / ``subagent_tree_budget`` the host set are
  what the snapshot states, and a resume puts the restored ones back on the
  host's object.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.snapshot import RUN_SCOPED_STATE_SNAPSHOT_KEY
from protocore.runtime.loop_state import UnwitnessedAwaitError
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.run_work_budget import RunWorkLedger
from protocore.runtime.subagent_budget import SubagentTreeBudget
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

_RC = LoopConstants(
    model_context_window=4096, max_subagent_runs_per_tree=4, max_total_tokens_per_tree=10_000
)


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


async def test_a_stored_wait_for_nothing_is_an_unwitnessed_await() -> None:
    stored = _engine().snapshot()
    stored["state"] = "awaiting"
    stored["pending_interrupts"] = []
    successor = _engine()
    with pytest.raises(UnwitnessedAwaitError):
        await successor.resume_from_snapshot(stored)


def test_the_hosts_ledger_and_tree_budget_are_in_the_snapshot() -> None:
    engine = _engine()
    ledger = RunWorkLedger(max_child_runs=4, max_tokens=10_000)
    ledger.reserve_child_runs(3)
    ledger.charge_tokens(input_tokens=900, output_tokens=100)
    engine.run_state.run_work_ledger = ledger
    budget = SubagentTreeBudget(3)
    budget._in_use = 2
    engine.run_state.subagent_tree_budget = budget
    state = engine.snapshot()[RUN_SCOPED_STATE_SNAPSHOT_KEY]
    assert state["run_work_ledger"]["child_runs_started"] == 3
    assert state["run_work_ledger"]["tokens_charged"] == 1_000
    assert state["subagent_tree_budget"] == {"capacity": 3, "in_use": 2}
    # The host's objects are kept, not replaced.
    assert engine.run_state.run_work_ledger is ledger
    assert engine.run_state.subagent_tree_budget is budget


def test_the_ledger_a_snapshot_mints_is_put_on_the_run_state() -> None:
    engine = _engine()
    assert engine.run_state.run_work_ledger is None
    engine.snapshot()
    minted = engine.run_state.run_work_ledger
    assert isinstance(minted, RunWorkLedger)
    engine.snapshot()
    assert engine.run_state.run_work_ledger is minted


async def test_a_resume_puts_the_restored_allowances_on_the_run_state() -> None:
    source = _engine()
    ledger = RunWorkLedger(max_child_runs=4, max_tokens=10_000)
    ledger.reserve_child_runs(3)
    ledger.charge_tokens(input_tokens=900, output_tokens=100)
    source.run_state.run_work_ledger = ledger
    source.run_state.subagent_tree_budget = SubagentTreeBudget(3)
    resumed = _engine()
    await resumed.resume_from_snapshot(source.snapshot())
    restored = resumed.run_state.run_work_ledger
    assert isinstance(restored, RunWorkLedger)
    assert restored.child_runs_started == 3
    assert restored.tokens_charged == 1_000
    rebuilt = resumed.run_state.subagent_tree_budget
    assert isinstance(rebuilt, SubagentTreeBudget)
    assert rebuilt.capacity == 3
    assert rebuilt.in_use == 0


async def test_a_self_resume_keeps_the_live_tree_budget() -> None:
    engine = _engine()
    budget = SubagentTreeBudget(3)
    permit = await budget.acquire()
    engine.run_state.subagent_tree_budget = budget
    await engine.resume_from_snapshot(engine.snapshot())
    assert engine.run_state.subagent_tree_budget is budget
    assert budget.in_use == 1
    await permit.release()


def test_a_ledger_of_the_hosts_own_type_is_refused_by_the_snapshot() -> None:
    from protocore._rs import UnbuiltError

    class _Ledger:
        def to_snapshot(self) -> dict:
            return {}

    engine = _engine()
    engine.run_state.run_work_ledger = _Ledger()
    with pytest.raises(UnbuiltError, match="run_work_ledger"):
        engine.snapshot()
