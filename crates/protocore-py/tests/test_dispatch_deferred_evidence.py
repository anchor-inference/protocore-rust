# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``_apply_deferred_tool_history`` over an outcome that carried evidence.

The reference hands the history tail the outcome ``_ingest_tool_evidence``
already took the records from (``query.py:4482``, ``:4711``), and the tail
never reads them: the result is appended as for any other outcome.
"""
from __future__ import annotations

from protocore.contracts.evidence import EvidenceRecord, RunTreeOrigin
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import MessageRole, ToolCall, ToolResultBlock
from protocore.runtime.query import _apply_deferred_tool_history
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.tool_dispatch import DispatchOutcome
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
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m", rc=LoopConstants()),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_an_outcome_with_evidence_records_is_appended_as_any_other() -> None:
    engine = _engine()
    call = ToolCall(id="c1", name="Read", arguments={"path": "a"})
    record = EvidenceRecord(
        record_id="r1",
        origin=RunTreeOrigin(run_id="r", root_run_id="r", depth=0),
        producer_id="trusted-tool",
        producer_revision="revision-1",
        subject_id="subject-r1",
        subject_reference="reference-r1",
        digest="digest-r1",
    )
    outcome = DispatchOutcome(
        tool_call=call, success=True, content="read a", is_error=False, evidence_records=(record,)
    )
    _apply_deferred_tool_history(engine, call, outcome)
    last = engine.history[-1]
    assert last.role is MessageRole.tool
    (block,) = last.content_blocks
    assert isinstance(block, ToolResultBlock)
    assert (block.tool_call_id, block.content, block.is_error) == ("c1", "read a", False)
