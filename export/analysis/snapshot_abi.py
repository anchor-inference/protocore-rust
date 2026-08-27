# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Prove one engine snapshot is the same wire record on both implementations.

Run the same file under the reference interpreter and under the wheel and diff
the two outputs. The first block is what an engine writes; the second is what a
second engine reads back out of a snapshot the OTHER implementation wrote, so a
disagreement shows up whichever direction it travels in.

    <reference python> export/analysis/snapshot_abi.py write  > a.json
    <wheel python>     export/analysis/snapshot_abi.py write  > b.json
    <reference python> export/analysis/snapshot_abi.py resume < b.json
    <wheel python>     export/analysis/snapshot_abi.py resume < a.json
"""
from __future__ import annotations

import asyncio
import json
import sys
from datetime import UTC, datetime

from protocore.contracts.runtime_constants import RuntimeConstants
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolPrecondition
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)

STAMP = datetime(2026, 3, 4, 5, 6, 7, 891011, tzinfo=UTC)


def build_engine() -> QueryEngine:
    config = QueryEngineConfig(
        run_id="run-abi",
        tenant_id="tenant-abi",
        session_id="session-abi",
        model_name="model-abi",
        account_id="account-abi",
        rc=RuntimeConstants(model_context_window=4_096),
        expected_terminal_tool="Answer",
        tool_preconditions=(ToolPrecondition(tool="Read", calls=2),),
    )
    return QueryEngine(
        config=config,
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def populate(engine: QueryEngine) -> None:
    engine.history.append(
        Message(
            role=MessageRole.user,
            content_blocks=[TextBlock(text="what changed?")],
            created_at=STAMP,
        )
    )
    engine.history.append(
        Message(
            role=MessageRole.assistant,
            content_blocks=[TextBlock(text="two files did")],
            created_at=STAMP,
        )
    )
    engine.turn_count = 4
    engine.last_heartbeat_ms = 1_700_000_000_123
    engine.last_observed_prompt_tokens = 2_048
    engine.total_usage.add(input_tokens=310, output_tokens=44, cache_read_tokens=12)
    engine.transition_to(LoopState.RUNNING)
    engine.record_tool_call("Read", ok=True)
    engine.record_tool_call("Grep", ok=False)
    engine._terminal_only_active = True
    engine._run_delegated = True
    engine._pre_terminal_self_verify_used = True
    engine._self_verify_extra_turns_used = 1
    engine._pre_dispatch_terminal_verify_used = True
    engine._terminal_candidate = {"message": "draft", "outcome": "ok"}
    engine._terminal_candidate_reveto_used = True
    engine._finalize_prose_gate_used = True
    engine._pointer_answer_repair_attempts = 2
    engine._pointer_answer_repair_released = True
    engine._circuit_broken_tools.add("Glob")
    engine._circuit_broken_tools.add("Bash")
    engine._circuit_breaker_notified_tools.add("Glob")
    engine._circuit_breaker_streak = {
        "tool_name": "Glob",
        "error_class": "workspace",
        "count": 2,
    }
    engine._tool_precondition_index = 1
    engine._tool_precondition_calls = 2
    engine._tool_precondition_attempts = 3
    engine._tool_precondition_last_error = "no such path"
    engine._pending_read_paths.append("/workspace/a.md")
    engine._pending_reads_satisfied.add("/workspace/b.md")
    engine._pending_reads_abandoned.add("/workspace/c.md")
    engine._pending_reads_forced_attempts = 1
    engine._turns_since_last_byte_adding_mutation = 5
    engine._longfile_forced_appends = 1
    engine._longfile_forced_finalizes = 1
    engine._longfile_active_path = "/workspace/big.py"
    engine._longfile_active_file_bytes = 9_001
    engine._longfile_active_file_lines = 320
    engine._longfile_mutation_deltas.append(4_096)
    engine._longfile_mutation_deltas.append(4_905)
    engine._longfile_last_mutation_truncated = True
    engine._longfile_finalized = False
    engine._longfile_truncated_paths.add("/workspace/big.py")
    engine._longfile_appends_per_path["/workspace/big.py"] = 2
    engine._longfile_salvage_seq = 3
    engine._longfile_voluntary_seal_used = True
    engine._pinned_tool_result_ids.add("toolu_aaaaaaaaaaaa")
    engine._identical_tool_counts["Read:/workspace/a.md"] = 3
    engine._loop_guard_nudge_count = 1
    engine._steer_queue.append({"id": "q1", "kind": "steer", "text": "focus", "attachments": []})
    engine._follow_up_queue.append({"id": "q2", "kind": "follow_up", "text": "then this", "attachments": []})
    engine._live_model_name = "model-live"
    engine._live_thinking_enabled = True
    engine._live_reasoning_effort = "high"
    engine._run_settled_emitted = True
    engine._soft_stop_cause = "tool_call_budget"
    engine._soft_stop_stage = "withdrawn"
    engine.compaction_state.retry_count = 1
    engine.compaction_state.summarised_turn_ids.add("turn-run-abi-1")
    engine.compaction_state.blob_refs_created.append("tenant-abi/deadbeef")
    engine._run_started_epoch = 1_700_000_000.0
    engine.begin_evidence_collection(ledger_id="ledger-abi")


def normalised(engine: QueryEngine) -> dict:
    """The engine's own reading of its state, in one comparable shape."""
    return {
        "state": engine.state.value,
        "turn_count": engine.turn_count,
        "history": [m.model_dump(mode="json") for m in engine.history],
        "usage": engine.total_usage.to_dict(),
        "last_observed_prompt_tokens": engine.last_observed_prompt_tokens,
        "last_heartbeat_ms": engine.last_heartbeat_ms,
        "compaction": {
            "retry_count": engine.compaction_state.retry_count,
            "summarised_turn_ids": sorted(engine.compaction_state.summarised_turn_ids),
            "blob_refs_created": list(engine.compaction_state.blob_refs_created),
        },
        "terminal_only_active": engine._terminal_only_active,
        "run_delegated": engine._run_delegated,
        "run_started_epoch": engine._run_started_epoch,
        "pre_terminal_self_verify_used": engine._pre_terminal_self_verify_used,
        "self_verify_extra_turns_used": engine._self_verify_extra_turns_used,
        "pre_dispatch_terminal_verify_used": engine._pre_dispatch_terminal_verify_used,
        "terminal_candidate": engine._terminal_candidate,
        "terminal_candidate_reveto_used": engine._terminal_candidate_reveto_used,
        "finalize_prose_gate_used": engine._finalize_prose_gate_used,
        "pointer_answer_repair_attempts": engine._pointer_answer_repair_attempts,
        "pointer_answer_repair_released": engine._pointer_answer_repair_released,
        "circuit_broken_tools": sorted(engine._circuit_broken_tools),
        "circuit_breaker_notified_tools": sorted(engine._circuit_breaker_notified_tools),
        "circuit_breaker_streak": engine._circuit_breaker_streak,
        "tool_precondition_index": engine._tool_precondition_index,
        "tool_precondition_calls": engine._tool_precondition_calls,
        "tool_precondition_attempts": engine._tool_precondition_attempts,
        "tool_precondition_last_error": engine._tool_precondition_last_error,
        "pending_read_paths": list(engine._pending_read_paths),
        "pending_reads_satisfied": sorted(engine._pending_reads_satisfied),
        "pending_reads_abandoned": sorted(engine._pending_reads_abandoned),
        "pending_reads_forced_attempts": engine._pending_reads_forced_attempts,
        "turns_since_last_byte_adding_mutation": engine._turns_since_last_byte_adding_mutation,
        "longfile_forced_appends": engine._longfile_forced_appends,
        "longfile_forced_finalizes": engine._longfile_forced_finalizes,
        "longfile_active_path": engine._longfile_active_path,
        "longfile_active_file_bytes": engine._longfile_active_file_bytes,
        "longfile_active_file_lines": engine._longfile_active_file_lines,
        "longfile_mutation_deltas": list(engine._longfile_mutation_deltas),
        "longfile_last_mutation_truncated": engine._longfile_last_mutation_truncated,
        "longfile_finalized": engine._longfile_finalized,
        "longfile_truncated_paths": sorted(engine._longfile_truncated_paths),
        "longfile_appends_per_path": dict(engine._longfile_appends_per_path),
        "longfile_salvage_seq": engine._longfile_salvage_seq,
        "longfile_voluntary_seal_used": engine._longfile_voluntary_seal_used,
        "pinned_tool_result_ids": sorted(engine._pinned_tool_result_ids),
        "identical_tool_counts": dict(engine._identical_tool_counts),
        "loop_guard_nudge_count": engine._loop_guard_nudge_count,
        "steer_queue": list(engine._steer_queue),
        "follow_up_queue": list(engine._follow_up_queue),
        "live_model_name": engine._live_model_name,
        "live_thinking_enabled": engine._live_thinking_enabled,
        "live_reasoning_effort": engine._live_reasoning_effort,
        "run_settled_emitted": engine._run_settled_emitted,
        "tool_call_ledger": engine.tool_call_ledger,
        "tool_call_ledger_seq": engine._tool_call_ledger_seq,
        "tool_call_ledger_truncated": engine.tool_call_ledger_truncated,
        "soft_stop_cause": engine._soft_stop_cause,
        "soft_stop_stage": engine._soft_stop_stage,
        "verification": engine.verification_lifecycle.snapshot(),
        "has_final_answer": engine.has_final_answer,
    }


def write() -> None:
    engine = build_engine()
    populate(engine)
    snapshot = engine.snapshot()
    # The wall-clock reading is the one field two processes cannot agree on.
    snapshot.pop("run_deadline_elapsed_seconds")
    print(json.dumps(snapshot, indent=2, sort_keys=False))


def resume() -> None:
    snapshot = json.load(sys.stdin)
    snapshot["run_deadline_elapsed_seconds"] = 0.0
    engine = build_engine()
    asyncio.run(engine.resume_from_snapshot(snapshot))
    print(json.dumps(normalised(engine), indent=2, sort_keys=True))


def next_turn() -> None:
    """Resume the other side's snapshot and state what the next turn asks for.

    The state agreeing is necessary and not sufficient: what a resumed run
    actually does is send a request, and the transcript it sends is built out
    of the state it was rehydrated with. So the turn is driven one round
    against the in-memory provider and the request it received is written out —
    every message, in order, with its role and its blocks. Two implementations
    that resume the same snapshot and then ask the model something different
    have not resumed it the same way.
    """
    from protocore.contracts.types import StopReason
    from protocore.runtime.query import query

    snapshot = json.load(sys.stdin)
    snapshot["run_deadline_elapsed_seconds"] = 0.0
    engine = build_engine()
    asyncio.run(engine.resume_from_snapshot(snapshot))
    # A rehydrated engine is mid-run. The realistic re-drive closes that run
    # and re-arms, which keeps the transcript — and the transcript is what the
    # next request is built from.
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()

    provider = engine.llm
    provider.queue_response(text="continuing", stop_reason=StopReason.end_turn)
    engine.history.append(
        Message(
            role=MessageRole.user,
            content_blocks=[TextBlock(text="continue")],
            created_at=STAMP,
        )
    )

    async def drive() -> list[str]:
        return [event.type.value async for event in query(engine)]

    events = asyncio.run(drive())
    asked = [
        {
            "role": message.role.value,
            "blocks": [block.model_dump(mode="json") for block in message.content_blocks],
        }
        for call in provider.calls
        for message in call.messages
    ]
    print(
        json.dumps(
            {"events": events, "asked": asked, "state": engine.state.value},
            indent=2,
            sort_keys=True,
        )
    )


if __name__ == "__main__":
    {"write": write, "resume": resume, "next-turn": next_turn}[sys.argv[1]]()
