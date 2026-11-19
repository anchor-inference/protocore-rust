# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a host writes into the engine's counters, and the usage it reports.

The reference keeps every counter as a Python integer and counts on from
any value. The native engine counts in ``i64``: a counter the host writes
(``engine.turn_count = n``, ``engine._tool_call_ledger_seq = n``,
``engine.total_usage.input_tokens = n``, ...) is held to ``±(2**53 - 1)``,
the range a resumed counter is held to: past it the write raises a
``ValueError`` naming it and nothing changed; a usage count a host's provider reports past it ends the
attempt with ``OverflowError``. Neither ever becomes a ``PanicException`` at
the next step, which a host's ``except Exception`` would not catch.
"""
from __future__ import annotations

import asyncio
import sys
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).parent))
import test_resume_counter_range_probe as probe  # noqa: E402

sys.path.remove(str(Path(__file__).parent))

LIMIT = 2**53 - 1

#: Counters a host can write, by the attribute it writes them through.
COUNTERS = [
    "turn_count",
    "_tool_call_ledger_seq",
    "_wire_round_seq",
    "_block_idx",
    "_pointer_answer_repair_attempts",
    "_tool_call_truncated_recovery_count",
    "_reasoning_length_cut_count",
    "_transient_stream_retry_count",
    "_persisted_history_epoch",
    "_provider_chain_advances",
    "_tool_precondition_index",
    "_tool_precondition_calls",
    "_tool_precondition_attempts",
    "last_observed_prompt_tokens",
    "compaction_backoff_left",
    "compaction_backoff_prompt_tokens",
    "_last_fitted_request_max_tokens",
]


@pytest.mark.parametrize("name", COUNTERS)
@pytest.mark.parametrize("value", [2**53, 2**63 - 1, -(2**63), 2**63, 10**30, -(2**53)])
def test_a_counter_past_the_range_is_refused_at_the_write(name: str, value: int) -> None:
    # Refused where it is written, with a ValueError naming the attribute,
    # and nothing changed: the attribute reads what it read before, and the
    # engine runs and snapshots as before - no UnbuiltError later, no
    # PanicException at the counter's next step.
    engine = probe._engine()
    setattr(engine, name, 5)
    with pytest.raises(ValueError, match=rf"engine\.{name} = {value} is outside the range"):
        setattr(engine, name, value)
    assert getattr(engine, name) == 5
    engine.snapshot()
    asyncio.run(_drain(engine.run(_go())))
    # A value within the range is taken as before.
    setattr(engine, name, 3)
    assert getattr(engine, name) == 3
    engine.snapshot()


#: Counters of the engine's ``compaction_state``.
STATE_COUNTERS = ["retry_count", "reactive_retry_count"]


@pytest.mark.parametrize("name", STATE_COUNTERS)
@pytest.mark.parametrize("value", [2**53, -(2**63), 10**30])
def test_a_compaction_state_counter_past_the_range_is_refused_at_the_write(name: str, value: int) -> None:
    engine = probe._engine()
    with pytest.raises(ValueError, match=rf"engine\.compaction_state\.{name} = {value} is outside"):
        setattr(engine.compaction_state, name, value)
    assert getattr(engine.compaction_state, name) == 0
    engine.snapshot()


@pytest.mark.parametrize("name", COUNTERS)
def test_a_value_that_is_not_a_count_is_still_held_as_on_the_pin(name: str) -> None:
    # The pin's attribute takes any object; a value that is not an integer is
    # held and read back, and only a use that would count on it refuses.
    engine = probe._engine()
    marker = object()
    setattr(engine, name, marker)
    assert getattr(engine, name) is marker
    setattr(engine, name, 4)
    assert getattr(engine, name) == 4


@pytest.mark.parametrize("name", COUNTERS)
@pytest.mark.parametrize("value", [LIMIT, -LIMIT, 0, 7])
def test_a_counter_within_the_range_is_kept(name: str, value: int) -> None:
    engine = probe._engine()
    setattr(engine, name, value)
    assert getattr(engine, name) == value


def test_a_turn_counts_on_from_the_top_of_the_range() -> None:
    engine = probe._engine()
    engine.turn_count = LIMIT
    asyncio.run(_drain(engine.run(_go())))
    assert engine.turn_count == LIMIT + 1
    engine._tool_call_ledger_seq = LIMIT
    engine.record_tool_call("read", ok=True)
    assert engine._tool_call_ledger_seq == LIMIT + 1


@pytest.mark.parametrize("value", [2**53, 2**63 - 1])
def test_a_usage_counter_past_the_range_is_refused(value: int) -> None:
    engine = probe._engine()
    with pytest.raises(ValueError, match=r"engine\.total_usage\.input_tokens = "):
        engine.total_usage.input_tokens = value
    assert engine.total_usage.input_tokens == 0


async def _drain(stream: Any) -> list[Any]:
    return [event async for event in stream]


def _go() -> Any:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])


class _Reporting:
    """A host provider whose stream reports ``usage``."""

    def __init__(self, usage: dict[str, Any]) -> None:
        self.usage = usage

    async def stream_with_tools(self, request: Any):  # noqa: ARG002
        from protocore.contracts.llm import LLMStreamEvent

        yield LLMStreamEvent(name="message_start", payload={})
        yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
        yield LLMStreamEvent(name="content_block_delta", payload={"text": "hi"})
        yield LLMStreamEvent(name="content_block_stop", payload={})
        yield LLMStreamEvent(name="usage", payload=self.usage)
        yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"})

    def count_tokens(self, text: str, model: str | None = None) -> int:  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine_with(provider: Any) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=65536),
        ),
        llm_provider=provider,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


@pytest.mark.parametrize(
    "usage",
    [
        {"input_tokens": 2**62},
        {"input_tokens": 2**63 - 1},
        {"output_tokens": 2**63 - 1},
        {"input_tokens": 3, "cache_read_input_tokens": 2**62},
        {"input_tokens": 3, "cache_creation_input_tokens": -(2**62)},
        {"input_tokens": 1e300},
        {"input_tokens": 2**63 - 1, "output_tokens": 2**63 - 1},
        {"input_tokens": 2**63 - 1, "cache_read_input_tokens": 2**63 - 1},
    ],
    ids=["2**62", "i64 max", "output i64 max", "cache read", "negative creation", "1e300",
         "both i64 max", "input and cache i64 max"],
)
def test_a_host_providers_usage_past_the_range_is_an_overflow_error(usage: dict[str, Any]) -> None:
    engine = _engine_with(_Reporting(usage))
    try:
        events = asyncio.run(_drain(engine.run(_go())))
    except BaseException as exc:  # noqa: BLE001 - a panic is a BaseException
        outcome = f"{type(exc).__name__}: {exc}"
    else:
        outcome = repr([e.payload for e in events if str(e.type.value) == "error"])
    # Refused before anything was added: the attempt raised OverflowError and
    # the run failed with the error event saying why, as for any exception of
    # a provider's stream; never a PanicException.
    assert "PanicException" not in outcome, outcome
    assert "past 9007199254740991, the largest count a native engine reads" in outcome, outcome
    assert engine.total_usage.input_tokens == 0, engine.total_usage


def test_a_host_providers_usage_at_the_top_of_the_range_is_counted() -> None:
    engine = _engine_with(_Reporting({"input_tokens": LIMIT, "output_tokens": LIMIT}))
    asyncio.run(_drain(engine.run(_go())))
    assert engine.total_usage.input_tokens == LIMIT
    assert engine.total_usage.output_tokens == LIMIT
    assert engine.total_usage.this_turn_input == LIMIT
