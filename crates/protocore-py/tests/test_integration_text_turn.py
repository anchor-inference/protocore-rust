# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A text turn without tools through ``async for`` on the wheel: the native
drive, the reference's events and history, and the history the host built in
Python sized as it was appended."""

from __future__ import annotations

import asyncio
import inspect

import pytest

import protocore._rs as rs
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


def _engine(**rc) -> tuple[QueryEngine, InMemoryLLMProvider]:
    llm = InMemoryLLMProvider()
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="bench-key",
            rc=LoopConstants(**rc),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    return engine, llm


def _user(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


async def test_a_text_turn_runs_natively_through_async_for() -> None:
    engine, llm = _engine()
    llm.queue_response(text="hi there")
    before = rs.runtime_info()
    gen = engine.run(_user("hello"))
    assert inspect.isasyncgen(gen)
    events = []
    async for event in gen:
        assert engine._current_turn_task is asyncio.current_task()
        events.append(event)
    after = rs.runtime_info()
    assert after["drives_native"] == before["drives_native"] + 1
    assert after["drives_total"] == before["drives_total"] + 1
    kinds = [event.type.value for event in events]
    # The reference's sequence.
    assert kinds == [
        "state_changed",
        "hook_fired",
        "message_start",
        "tool_surface_advertised",
        "content_block_start",
        "content_block_delta",
        "content_block_stop",
        "message_stop",
    ]
    stop = events[-1].payload
    assert stop["stop_reason"] == "end_turn"
    assert stop["outcome"] == "completed"
    assert stop["has_final_answer"] is True
    assert str(engine.state) in ("completed", "LoopState.COMPLETED")
    assert [m.role.value for m in engine.history] == ["user", "assistant"]
    assert engine.history[-1].content_blocks[0].text == "hi there"
    assert engine._current_turn_task is None


async def test_a_long_history_built_in_python_is_sized_as_it_is_appended() -> None:
    engine, llm = _engine(model_context_window=4_000_000)
    for i in range(3000):
        role = MessageRole.user if i % 2 == 0 else MessageRole.assistant
        engine.history.append(Message(role=role, content_blocks=[TextBlock(text=f"m{i} " + "x" * 400)]))
    llm.queue_response(text="done")
    async for _ in engine.run(_user("go")):
        pass
    assert len(engine.history) == 3002
    assert engine.history[-1].content_blocks[0].text == "done"


async def test_a_host_provider_error_reaches_the_terminal_with_its_verdict() -> None:
    from protocore.contracts.llm import LLMProviderError, ProviderFailure, ProviderFailureReason

    class Failing(InMemoryLLMProvider):
        async def stream_with_tools(self, request):  # type: ignore[override]
            raise LLMProviderError(
                "bad gateway",
                retryable=False,
                classified=ProviderFailure(reason=ProviderFailureReason.auth, retryable=False),
            )
            yield  # pragma: no cover

    engine, _ = _engine()
    engine.llm = Failing()
    events = [event async for event in engine.run(_user("hello"))]
    error, stop = events[-2], events[-1]
    # The pin's payloads for the same provider error.
    assert error.payload == {
        "kind": "llm_provider_error",
        "message": "bad gateway",
        "classified_reason": "auth",
        "retryable": False,
        "should_fallback": False,
    }
    assert stop.payload["outcome"] == "failed"
    assert stop.payload["cause"] == {
        "kind": "llm_provider_error",
        "detail": "bad gateway",
        "failure": {
            "reason": "auth",
            "retryable": False,
            "should_fallback": False,
            "retry_after_seconds": None,
            "provider_message": "",
        },
    }
    assert stop.payload["recoverable_after"] is None


async def test_the_cache_observer_runs_in_the_consuming_task_on_the_loop_thread() -> None:
    import threading

    from protocore.contracts.llm import LLMStreamEvent

    seen = []

    class Observer:
        def record_run_cache_hit_rate(self, **kwargs) -> None:
            seen.append((kwargs, threading.get_ident(), asyncio.current_task()))

    engine, llm = _engine()
    engine.config = type(engine.config)(
        **{**{k: getattr(engine.config, k) for k in ("run_id", "tenant_id", "account_id",
                                                      "session_id", "model_name",
                                                      "tool_rules_mark_key", "rc")},
           "cache_observer": Observer()},
    )
    llm.queue_scripted_stream([
        LLMStreamEvent(name="content_block_delta", payload={"kind": "text", "text": "hi"}),
        LLMStreamEvent(name="usage", payload={"input_tokens": 40, "cache_read_input_tokens": 8}),
        LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"}),
    ])
    before = rs.runtime_info()["inline_host_calls"]
    async for _ in engine.run(_user("hello")):
        consumer = asyncio.current_task()
    assert len(seen) == 1
    kwargs, thread, task = seen[0]
    assert kwargs == {"tenant_id": "t", "cache_read_tokens": 8, "prompt_tokens": 40,
                      "cache_breakpoint_count": 1}
    # The trampoline: the host's sync method runs on the loop's thread, in the
    # task that consumes the turn, never on a worker.
    assert thread == threading.get_ident()
    assert task is consumer
    assert rs.runtime_info()["inline_host_calls"] > before


_SLOTS = {
    "llm_provider": "InMemoryLLMProvider",
    "tool_registry": "InMemoryToolRegistry",
    "event_stream": "InMemoryEventStream",
    "hook_manager": "InMemoryHookManager",
    "skill_store": "InMemorySkillStore",
    "blob_store": "InMemoryBlobStore",
}


def _engine_of(python_slots: frozenset[str] = frozenset()) -> tuple[QueryEngine, object]:
    """An engine on the extension's native twins of the adapters
    (``protocore._rs._testing``), except the slots named, which get the pin's
    Python adapters of ``protocore.tests_support.adapters``."""
    import protocore._rs._testing as twins
    import protocore.tests_support.adapters as pin

    ports = {slot: getattr(pin if slot in python_slots else twins, name)() for slot, name in _SLOTS.items()}
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 tool_rules_mark_key="bench-key", rc=LoopConstants()),
        **ports,
    )
    return engine, ports["llm_provider"]


async def _inline_calls(python_slots: frozenset[str] = frozenset()) -> dict[str, int]:
    before = rs.runtime_info()
    if "py_enter_on_workers" not in before:
        pytest.skip("a build without the GIL counter")
    engine, llm = _engine_of(python_slots)
    llm.queue_response(text="hi there")
    async for _ in engine.run(_user("hello")):
        pass
    after = rs.runtime_info()
    return {
        key: after[key] - before[key]
        for key in ("drives_native", "inline_host_calls", "branch_host_tasks", "py_enter_on_workers")
    }


async def test_a_text_turn_makes_fourteen_calls_into_the_host_inline() -> None:
    # What a plain text turn asks of the host: each a call the consumer makes
    # in its own task. A new one on this path is a step into Python on every
    # turn; the number moves only with a change that means it to. Counted by
    # a build with the GIL counter (feature `count-gil`), as the gate builds,
    # on the native twins of the adapters: the engine's own calls, without a
    # Python test double's.
    assert await _inline_calls() == {
        "drives_native": 1,
        "inline_host_calls": 14,
        "branch_host_tasks": 0,
        "py_enter_on_workers": 0,
    }


async def test_the_pins_python_adapters_add_only_their_own_calls_to_the_fourteen() -> None:
    # protocore.tests_support is the pin's Python: its provider is stepped
    # from the consumer (the call and one step per event of "hi there"), its
    # event stream's emit is called for each of the turn's two stream events,
    # and the other four are called as the twins are. One pin adapter at a
    # time, then all six: the engine's fourteen stay, the rest is the doubles'.
    own = {"llm_provider": 6, "event_stream": 2}
    for slot in _SLOTS:
        moved = await _inline_calls(frozenset({slot}))
        assert moved["inline_host_calls"] == 14 + own.get(slot, 0), slot
        assert (moved["drives_native"], moved["py_enter_on_workers"]) == (1, 0), slot
    assert await _inline_calls(frozenset(_SLOTS)) == {
        "drives_native": 1,
        "inline_host_calls": 22,
        "branch_host_tasks": 0,
        "py_enter_on_workers": 0,
    }


async def test_the_pins_provider_and_stream_make_exactly_their_own_calls() -> None:
    # The six and the two counted from inside the doubles themselves.
    import protocore.tests_support.adapters as pin

    steps: list[str] = []

    class Provider(pin.InMemoryLLMProvider):
        async def stream_with_tools(self, request):  # type: ignore[override]
            steps.append("call")
            async for event in super().stream_with_tools(request):
                steps.append(event.name)
                yield event

    class Events(pin.InMemoryEventStream):
        async def emit(self, event):  # type: ignore[override]
            steps.append("emit")
            await super().emit(event)

    before = rs.runtime_info()
    if "py_enter_on_workers" not in before:
        pytest.skip("a build without the GIL counter")
    llm = Provider()
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 tool_rules_mark_key="bench-key", rc=LoopConstants()),
        llm_provider=llm, tool_registry=pin.InMemoryToolRegistry(), event_stream=Events(),
        hook_manager=pin.InMemoryHookManager(), skill_store=pin.InMemorySkillStore(),
        blob_store=pin.InMemoryBlobStore(),
    )
    llm.queue_response(text="hi there")
    async for _ in engine.run(_user("hello")):
        pass
    moved = rs.runtime_info()["inline_host_calls"] - before["inline_host_calls"]
    assert steps.count("emit") == 2
    assert len(steps) - steps.count("emit") == 6
    assert moved == 14 + len(steps)

