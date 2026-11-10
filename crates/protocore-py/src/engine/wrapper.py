# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The Python side of the engine object, run once when the extension loads.

``build(core)`` makes ``QueryEngine``, a subclass of the native
``QueryEngineCore`` whose only Python is what must be Python: ``run`` is a
real async generator (``inspect.isasyncgenfunction`` holds, ``athrow`` and
``aclose`` behave as the reference's), one loop over the native turn. ``await
turn.next()`` is the trampoline that runs the turn's calls into the host in
the task iterating the generator; the ``finally`` closes the stream, so the
turn's own closing part runs on ``aclose()``, on a generator dropped half-way
and after a cancellation.
"""

import asyncio
import dataclasses


def build(core):
    class QueryEngine(core):
        """Per-conversation engine instance: the native engine object."""

        def __init__(
            self,
            *,
            config,
            llm_provider,
            tool_registry,
            event_stream,
            hook_manager,
            skill_store,
            blob_store,
            compaction_provider=None,
            provider_chain=None,
            background_pool=None,
            lifecycle_hooks=None,
            tool_safety_policies=None,
            compaction_providers=None,
            tool_outcome_store=None,
        ):
            # The pin's signature, so a missing or unknown keyword fails as
            # the pin's does; ``QueryEngine.__new__(QueryEngine)`` alone
            # leaves the object without an engine, as on the pin.
            self._init_native(
                config=config,
                llm_provider=llm_provider,
                tool_registry=tool_registry,
                event_stream=event_stream,
                hook_manager=hook_manager,
                skill_store=skill_store,
                blob_store=blob_store,
                compaction_provider=compaction_provider,
                provider_chain=provider_chain,
                background_pool=background_pool,
                lifecycle_hooks=lifecycle_hooks,
                tool_safety_policies=tool_safety_policies,
                compaction_providers=compaction_providers,
                tool_outcome_store=tool_outcome_store,
            )

        async def run(self, initial_message=None):
            """Run one turn end-to-end. Yields events as they happen."""
            turn = self._open_turn(initial_message)
            try:
                while True:
                    try:
                        event = await turn.next()
                    except StopAsyncIteration:
                        return
                    yield event
            finally:
                await turn.close()

    QueryEngine.__module__ = "protocore.runtime.query_engine"
    QueryEngine.__qualname__ = "QueryEngine"
    QueryEngine.run.__qualname__ = "QueryEngine.run"
    QueryEngine.__init__.__qualname__ = "QueryEngine.__init__"
    return QueryEngine


def build_query(open_prepared_turn):
    """``_query(engine)`` of ``protocore.runtime.query``: deliberately not an
    async generator, so the per-turn reset happens when it is called; the
    events come from ``_projected_turn_events``, a real async generator over
    the native turn."""

    def _query(engine):
        """Drive one already-prepared turn through the public delivery boundary."""
        return _projected_turn_events(open_prepared_turn(engine))

    async def _projected_turn_events(turn):
        """The body of :func:`_query`, split out so the reset above stays eager."""
        try:
            while True:
                try:
                    event = await turn.next()
                except StopAsyncIteration:
                    return
                yield event
        finally:
            await turn.close()

    for function in (_query, _projected_turn_events):
        function.__module__ = "protocore.runtime.query"
        function.__qualname__ = function.__name__
    return _query


def build_config(core):
    class QueryEngineConfig(core):
        """Immutable per-conversation config bound at engine construction."""

        __slots__ = ()

        # The frozen dataclass's own methods: assignment and deletion refuse,
        # ``object.__setattr__`` reaches the field's native setter.
        def __setattr__(self, name, value):
            raise dataclasses.FrozenInstanceError(f"cannot assign to field {name!r}")

        def __delattr__(self, name):
            raise dataclasses.FrozenInstanceError(f"cannot delete field {name!r}")

    QueryEngineConfig.__module__ = "protocore.runtime.query_engine"
    QueryEngineConfig.__qualname__ = "QueryEngineConfig"
    return QueryEngineConfig


async def _event_wait(event):
    """``await engine._stop_requested.wait()``."""
    if event.is_set():
        return True
    fut = asyncio.get_running_loop().create_future()
    event._add_waiter(fut)
    try:
        await fut
        return True
    finally:
        event._remove_waiter(fut)
