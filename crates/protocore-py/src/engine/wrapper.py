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
import contextlib
import dataclasses
import logging

_logger = logging.getLogger("protocore.runtime.query_engine")


def build(core, unbuilt):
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

        async def replace_history(self, messages, *, reason):
            """Put ``messages`` in place of the history, and retire everything derived from the old one."""
            return await self._replace_history(messages, reason)

        @contextlib.asynccontextmanager
        async def driving_turn(self):
            """Hold the cancellation handle and the closing snapshot for one drive."""
            self._current_turn_task = asyncio.current_task()
            try:
                yield
            finally:
                self._current_turn_task = None
                if self.is_terminal:
                    from protocore.runtime import soft_stop as _soft_stop

                    _soft_stop.leave(self)
                await self._persist_snapshot()
                await asyncio.shield(
                    asyncio.ensure_future(self.retire_own_background_work())
                )

        async def retire_own_background_work(self):
            """Stop the background work this run owns, once the run is over."""
            from protocore.runtime.loop_state import is_terminal

            scope = self.config.work_session_id
            pool = self.background_pool
            if not scope or scope == self.config.session_id or pool is None:
                return
            if not is_terminal(self.state):
                return
            stopper = getattr(pool, "stop_session", None)
            if stopper is None:
                return
            try:
                await stopper(scope, self.config.rc.child_run_retire_grace_seconds)
            except unbuilt:
                # A part of the wheel not built yet is not a failure to
                # clean up: it goes on to the caller.
                raise
            except Exception:
                _logger.warning(
                    "DIAG engine.retire_background_failed run=%s tenant=%s scope=%s",
                    self.config.run_id,
                    self.config.tenant_id,
                    scope,
                    exc_info=True,
                )

        async def seal_candidate_and_persist(self, candidate):
            """Seal a typed candidate and durably snapshot it before verification."""
            from protocore.contracts.evidence import VerificationState

            lifecycle = self.verification_lifecycle
            if lifecycle.state is VerificationState.candidate_ready:
                if lifecycle.candidate != candidate:
                    raise ValueError("a different verification candidate is already sealed")
            else:
                self.seal_candidate(candidate)
            await self._persist_snapshot()

        async def persist_verification_lifecycle(self):
            """Durably checkpoint the current typed verification lifecycle."""
            await self._persist_snapshot()

        async def persist_snapshot(self):
            """Write the run's durable state: whatever ``_persist_snapshot`` is now, the instance's first."""
            await self._persist_snapshot()

        async def _restore_provider_chain_position(self, snapshot):
            """Put the run back on the provider-chain rung it had reached, and the snapshot's model on the config."""
            await self._seat_provider_chain(snapshot)

        async def _persist_snapshot(self):
            """Write the snapshot via :class:`IEventStream`, serialised on a worker thread."""
            from protocore.contracts.types import Event as DurableEvent

            snapshot = await asyncio.to_thread(self.snapshot)
            await self.events.emit(
                DurableEvent(
                    run_id=self.config.run_id,
                    name="state_snapshot",
                    payload={
                        "tenant_id": self.config.tenant_id,
                        "snapshot": snapshot,
                    },
                )
            )

    QueryEngine.__module__ = "protocore.runtime.query_engine"
    QueryEngine.__qualname__ = "QueryEngine"
    QueryEngine.run.__qualname__ = "QueryEngine.run"
    QueryEngine.__init__.__qualname__ = "QueryEngine.__init__"
    for name in (
        "replace_history",
        "retire_own_background_work",
        "seal_candidate_and_persist",
        "persist_verification_lifecycle",
        "persist_snapshot",
        "_restore_provider_chain_position",
        "_persist_snapshot",
    ):
        getattr(QueryEngine, name).__qualname__ = f"QueryEngine.{name}"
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
