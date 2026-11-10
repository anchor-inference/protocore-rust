# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The tool-call ledger and the effort / settle attributes on the wheel's engine.

What ``record_tool_call`` writes is what the crate's turn reads for the
run-settled event; the private attributes are slots over the same state, so a
write through one is what the next turn sees.
"""
from __future__ import annotations

import pytest


def _engine(**rc):
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=4096, **rc),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_the_ledger_keeps_its_head_counts_on_and_hands_out_copies() -> None:
    engine = _engine(run_tool_call_ledger_max_entries=2)
    engine.record_tool_call("Read", ok=True)
    engine.record_tool_call("Edit", ok=0)
    engine.record_tool_call("Bash", ok=True)
    ledger = engine.tool_call_ledger
    assert ledger == [
        {"seq": 1, "name": "Read", "ok": True},
        {"seq": 2, "name": "Edit", "ok": False},
    ]
    ledger[0]["name"] = "changed"
    ledger.append({})
    assert engine.tool_call_ledger[0]["name"] == "Read"
    assert len(engine.tool_call_ledger) == 2
    assert engine.tool_call_ledger_truncated is True
    assert engine._tool_call_ledger_seq == 3
    assert engine._tool_call_ledger_truncated is True


def test_ok_is_keyword_only_as_on_the_pin() -> None:
    engine = _engine()
    with pytest.raises(TypeError):
        engine.record_tool_call("Read", True)  # type: ignore[misc]


def test_the_attributes_are_the_engine_state() -> None:
    engine = _engine()
    assert engine._live_reasoning_effort is None
    assert engine._classified_reasoning_effort is None
    assert engine._reasoning_effort_classified is False
    assert engine._run_settled_emitted is False
    engine._classified_reasoning_effort = "high"
    engine._reasoning_effort_classified = True
    engine._run_settled_emitted = True
    snapshot = engine.snapshot()
    assert snapshot["classified_reasoning_effort"] == "high"
    assert snapshot["reasoning_effort_classified"] is True
    assert snapshot["run_settled_emitted"] is True
    assert "_run_settled_emitted" not in engine.__dict__
