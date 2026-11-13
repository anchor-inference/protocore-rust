# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A turn with a live lifecycle registry, through ``async for`` on the wheel.

The coordinates the loop fires itself (``run_start``, ``turn_start``,
``context_transform``, ``request_prepare``, ``response_received``,
``turn_end``, ``run_finalize``) dispatch to the registry's handlers with the
pin's payloads, yield the ``hook_fired`` envelope, end the turn on a veto, and
build the request from the context a ``context_transform`` chain returns.
"""
from __future__ import annotations

from typing import Any

from protocore.contracts.middleware import (
    LifecycleContext,
    LifecycleDecision,
    LifecycleVerdict,
    RegistrationKind,
)
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import HookEvent, Message, MessageRole, TextBlock
from protocore.hooks import HookManager
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(registry: HookManager, **config: Any) -> tuple[QueryEngine, InMemoryLLMProvider]:
    llm = InMemoryLLMProvider()
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="bench-key",
            rc=LoopConstants(typed_hooks_enabled=True),
            **config,
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        lifecycle_hooks=registry,
    )
    return engine, llm


def _user(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


def _observe(registry: HookManager, point: HookEvent, seen: list[LifecycleContext]) -> None:
    registry.register(point, RegistrationKind.observe, seen.append, owner="audit")


def _fired(events: list[Any]) -> list[dict[str, Any]]:
    return [e.payload for e in events if e.type.value == "hook_fired" and "hook" in e.payload]


POINTS = (
    HookEvent.run_start,
    HookEvent.turn_start,
    HookEvent.context_transform,
    HookEvent.request_prepare,
    HookEvent.response_received,
    HookEvent.turn_end,
    HookEvent.run_finalize,
)


async def test_every_coordinate_of_a_text_turn_reaches_its_handler_with_the_pins_payload() -> None:
    registry = HookManager()
    seen: dict[HookEvent, list[LifecycleContext]] = {p: [] for p in POINTS}
    for point in POINTS:
        _observe(registry, point, seen[point])
    engine, llm = _engine(registry)
    llm.queue_response(text="hi there")
    events = [e async for e in engine.run(_user("hello"))]

    assert [p["hook"] for p in _fired(events)] == [p.value for p in POINTS]
    assert all(p["decision"] == "allow" for p in _fired(events))
    for point, contexts in seen.items():
        (context,) = contexts
        assert (context.run_id, context.session_id, context.tenant_id) == ("r", "s", "t")
        assert context.point is point
    assert seen[HookEvent.run_start][0].payload == {"run_id": "r"}
    assert seen[HookEvent.turn_start][0].payload == {"assistant_message_idx": 1, "history_len": 1}
    transform = seen[HookEvent.context_transform][0].payload
    assert transform["history_len"] == 1
    assert transform["active_language"] == "en"
    assert isinstance(transform["system_prompt_sections"], list)
    assert seen[HookEvent.request_prepare][0].payload == {"model": "m", "message_count": 1}
    assert seen[HookEvent.response_received][0].payload == {
        "finish_reason": "stop",
        "tool_call_count": 0,
        "text_length": len("hi there"),
    }
    assert seen[HookEvent.turn_end][0].payload == {
        "assistant_message_idx": 1,
        "finish_reason": "stop",
        "tool_call_count": 0,
        "terminal": False,
    }
    final = seen[HookEvent.run_finalize][0].payload
    assert final["run_id"] == "r" and final["error"] is None
    assert final["state"] == str(engine.state.value)


async def test_a_veto_at_run_start_ends_the_turn_before_any_request() -> None:
    registry = HookManager()
    registry.register(
        HookEvent.run_start,
        RegistrationKind.decide,
        lambda _ctx: LifecycleDecision(verdict=LifecycleVerdict.deny, reason="closed"),
        owner="gate",
    )
    engine, llm = _engine(registry)
    llm.queue_response(text="never asked")
    events = [e async for e in engine.run(_user("hello"))]
    assert llm.calls == ()
    fired = _fired(events)
    assert fired[0] == {"hook": "run_start", "decision": "deny", "reason": "closed", "decided_by": "gate"}
    stop = [e for e in events if e.type.value == "message_stop"][-1].payload
    assert {k: stop[k] for k in ("stop_reason", "hook", "reason")} == {
        "stop_reason": "hook_denied",
        "hook": "run_start",
        "reason": "closed",
    }


async def test_a_veto_at_turn_start_stops_with_the_verdict_and_the_decider() -> None:
    registry = HookManager()
    registry.register(
        HookEvent.turn_start,
        RegistrationKind.decide,
        lambda _ctx: LifecycleDecision(verdict=LifecycleVerdict.deny, reason="not now"),
        owner="gate",
    )
    engine, llm = _engine(registry)
    llm.queue_response(text="never asked")
    events = [e async for e in engine.run(_user("hello"))]
    assert llm.calls == ()
    stop = [e for e in events if e.type.value == "message_stop"][-1].payload
    assert {k: stop[k] for k in ("stop_reason", "hook", "verdict", "reason", "decided_by")} == {
        "stop_reason": "hook_denied",
        "hook": "turn_start",
        "verdict": "deny",
        "reason": "not now",
        "decided_by": "gate",
    }


def _system_text(request: Any) -> str:
    system = request.messages[0]
    assert system.role == MessageRole.system
    return "\n".join(b.text for b in system.content_blocks if hasattr(b, "text"))


async def test_the_sections_a_transform_returns_are_what_the_request_is_built_from() -> None:
    registry = HookManager()
    registry.register(
        HookEvent.context_transform,
        RegistrationKind.transform,
        lambda ctx: {**ctx.payload, "system_prompt_sections": ["THE SECTION THE HOST SUBSTITUTED"]},
        owner="rewriter",
    )
    engine, llm = _engine(registry, system_prompt_sections=["the original section"])
    llm.queue_response(text="ok")
    [e async for e in engine.run(_user("hello"))]
    (request,) = llm.calls
    assert "THE SECTION THE HOST SUBSTITUTED" in _system_text(request)
    assert "the original section" not in _system_text(request)


async def test_a_transform_that_names_the_wrong_shape_leaves_the_context_alone() -> None:
    registry = HookManager()
    registry.register(
        HookEvent.context_transform,
        RegistrationKind.transform,
        lambda ctx: {**ctx.payload, "system_prompt_sections": ["fine", 3], "active_language": 7},
        owner="rewriter",
    )
    engine, llm = _engine(registry, system_prompt_sections=["the original section"])
    llm.queue_response(text="ok")
    [e async for e in engine.run(_user("hello"))]
    (request,) = llm.calls
    assert "the original section" in _system_text(request)
    assert "fine" not in _system_text(request)


async def test_a_handler_that_raises_is_isolated_and_named_in_the_event() -> None:
    registry = HookManager()

    def boom(_ctx: LifecycleContext) -> None:
        raise RuntimeError("audit sink down")

    registry.register(HookEvent.turn_end, RegistrationKind.observe, boom, owner="audit")
    engine, llm = _engine(registry)
    llm.queue_response(text="ok")
    events = [e async for e in engine.run(_user("hello"))]
    (fired,) = _fired(events)
    assert fired["hook"] == "turn_end" and fired["decision"] == "allow"
    assert len(fired["failures"]) == 1 and "audit sink down" in fired["failures"][0]
    stop = [e for e in events if e.type.value == "message_stop"][-1].payload
    assert stop["stop_reason"] == "end_turn"
