# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A method replaced on the in-memory hook manager or event stream after the
engine took it is what the turn calls.

The reference looks ``engine.hooks.invoke`` (``events.emit``) up at every
call. The wheel's engine takes the extension's in-memory objects as native
ports; their ``__setattr__`` bumps a watch the port reads, and once anything
was set on the instance every call goes to the object itself.
"""
from __future__ import annotations

from protocore.contracts.hooks import HookResult
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import HookEvent, Message, MessageRole, TextBlock
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(hooks: InMemoryHookManager, events: InMemoryEventStream) -> QueryEngine:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=4096),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=events,
        hook_manager=hooks,
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _turn(engine: QueryEngine) -> None:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    async for _event in engine.run(message):
        pass


async def test_a_hook_invoke_replaced_after_construction_is_called() -> None:
    hooks, events = InMemoryHookManager(), InMemoryEventStream()
    engine = _engine(hooks, events)
    seen: list[str] = []

    async def invoke(event, payload, tenant_id):
        seen.append(HookEvent(event).value)
        return HookResult()

    hooks.invoke = invoke
    await _turn(engine)
    assert seen == ["user_prompt_submit"]
    # The native manager was not reached.
    assert hooks.invocations == []


async def test_an_untouched_hook_manager_stays_native() -> None:
    hooks, events = InMemoryHookManager(), InMemoryEventStream()
    engine = _engine(hooks, events)
    await _turn(engine)
    assert [HookEvent(e).value for e, _p, _t in hooks.invocations] == ["user_prompt_submit"]


async def test_an_event_emit_replaced_after_construction_is_called() -> None:
    hooks, events = InMemoryHookManager(), InMemoryEventStream()
    engine = _engine(hooks, events)
    emitted: list[str] = []

    async def emit(event):
        emitted.append(event.name)

    events.emit = emit
    await _turn(engine)
    assert emitted
    assert events.stream_for("t", "run-1") == []


async def test_a_replaced_method_put_back_is_the_native_one_again() -> None:
    hooks, events = InMemoryHookManager(), InMemoryEventStream()
    engine = _engine(hooks, events)

    async def invoke(event, payload, tenant_id):
        raise AssertionError("the patch was removed")

    hooks.invoke = invoke
    del hooks.invoke
    await _turn(engine)
    assert [HookEvent(e).value for e, _p, _t in hooks.invocations] == ["user_prompt_submit"]
