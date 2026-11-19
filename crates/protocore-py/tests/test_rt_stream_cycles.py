# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A cycle through a native turn stream is collected, as the pin collects the
same cycle through its async generator.

A turn stream keeps the task that first stepped it and that task's event loop;
a task whose result is the stream it stepped is a cycle ``Task -> TurnStream ->
Task``.
"""
from __future__ import annotations

import asyncio
import gc
import weakref



def _engine():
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

    llm = InMemoryLLMProvider()
    llm.queue_response(text="hello there")
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m"),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]))
    return engine


def _opener(generator):
    """The native opener the wheel's async generator iterates the stream of."""
    cells = dict(zip(generator.__code__.co_freevars, generator.__closure__ or ()))
    return cells["opener"].cell_contents


def _cycle(finish: bool) -> weakref.ref:
    """A task whose result is the native stream it stepped (``Task ->
    TurnStream -> Task``), the stream run to its end (``finish``) or left
    after its first event; the loop closed, nothing outside holding either."""
    from protocore.runtime import query

    loop = asyncio.new_event_loop()
    try:
        async def step():
            stream = _opener(query._query_raw)(_engine())
            await stream.next()
            if finish:
                while True:
                    try:
                        await stream.next()
                    except StopAsyncIteration:
                        break
            return stream

        task = loop.create_task(step())
        loop.run_until_complete(task)
        assert task.result().task is task
        gone = weakref.ref(task)
        del task
    finally:
        loop.close()
    return gone


def test_a_task_holding_the_stream_it_stepped_is_collected_once_the_turn_ended() -> None:
    gone = _cycle(finish=True)
    gc.collect()
    assert gone() is None
