# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A ``ToolDispatcher`` the host puts on the engine is the one the turn uses.

``_ensure_tool_dispatcher(engine)`` (``runtime/query.py:13582``) reuses the
object at ``engine._tool_dispatcher`` when it is a ``ToolDispatcher``, a
subclass included: the serial dispatch, the deferred drain of a fanned-out
batch and the replay's consecutive-error cap go through it. Anything else
there is passed over, and a re-arm or ``del`` puts the engine's own back.
"""
from __future__ import annotations

from collections.abc import AsyncIterator
from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.llm import LLMRequest, LLMStreamEvent
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import (
    Message,
    MessageRole,
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResult,
    ToolResultBlock,
)
from protocore.runtime.events import EventType, TurnEvent
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.tool_dispatch import DispatchOutcome, ToolDispatcher
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _ReadTool(Tool):
    is_concurrent_safe = True
    is_destructive = False
    tool_name = "Read"

    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []

    @property
    def name(self) -> str:
        return self.tool_name

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name=self.tool_name,
            description="a file",
            parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=[]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self.calls.append(dict(arguments))
        return ToolResult(tool_call_id="tc", content=f"native {arguments.get('path')}")


class _RecordingDispatcher(ToolDispatcher):
    """Answers every call itself, as the pin's test double does."""

    def __init__(self) -> None:
        self.calls: list[str] = []
        self.policies: list[Any] = []
        self.started: list[str] = []
        self.intent_states: list[list[str]] = []
        self.engine: QueryEngine | None = None

    async def dispatch(self, *, tool_call, ctx, visibility_policy, timeout_seconds, **rest):  # type: ignore[no-untyped-def]
        self.calls.append(tool_call.id)
        self.policies.append(visibility_policy)
        start = rest.get("on_dispatch_start")
        if start is not None:
            await start(tool_call)
            self.started.append(tool_call.id)
            if self.engine is not None:
                self.intent_states.append([i.state for i in self.engine.open_intents])
        yield TurnEvent(
            type=EventType.TOOL_RESULT,
            run_id=ctx.run_id,
            payload={
                "tool_call_id": tool_call.id,
                "success": True,
                "content_blocks": [{"type": "text", "text": "host"}],
            },
        )
        yield DispatchOutcome(
            tool_call=tool_call,
            success=True,
            content=f"host {tool_call.arguments.get('path')}",
            is_error=False,
            approval_required=False,
        )


class _WriteTool(_ReadTool):
    """Not safe to repeat: the serial dispatch makes its record durable first."""

    is_concurrent_safe = False
    is_destructive = True
    tool_name = "Write"


def _tool_calls(*calls: tuple[str, str], tool: str = "Read") -> list[LLMStreamEvent]:
    events = [LLMStreamEvent(name="message_start", payload={})]
    for call_id, path in calls:
        events += [
            LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": call_id, "tool_name": tool}),
            LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": call_id, "final_input": {"path": path}}),
        ]
    events.append(LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"}))
    return events


def _prose(text: str) -> list[LLMStreamEvent]:
    return [
        LLMStreamEvent(name="message_start", payload={}),
        LLMStreamEvent(name="content_block_start", payload={"kind": "text"}),
        LLMStreamEvent(name="content_block_delta", payload={"text": text}),
        LLMStreamEvent(name="content_block_stop", payload={}),
        LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"}),
    ]


class _ScriptedLLM:
    def __init__(self, scripts: list[list[LLMStreamEvent]]) -> None:
        self._scripts = scripts
        self._idx = 0

    async def stream_with_tools(self, request: LLMRequest) -> AsyncIterator[LLMStreamEvent]:  # noqa: ARG002
        idx = min(self._idx, len(self._scripts) - 1)
        self._idx += 1
        for ev in self._scripts[idx]:
            yield ev

    def count_tokens(self, text, model=None) -> int:  # type: ignore[no-untyped-def]  # noqa: ARG002
        return max(1, len(text) // 4)


def _engine(llm: _ScriptedLLM, tool: Tool) -> QueryEngine:
    registry = InMemoryToolRegistry()
    registry.register(tool)
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-host-dispatcher",
            tenant_id="tenant-test",
            session_id="sess",
            model_name="m",
            rc=LoopConstants(
                model_context_window=8_192,
                tool_surface_forced_pins=("Read",),
            ),
        ),
        llm_provider=llm,  # type: ignore[arg-type]
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


async def _run(engine: QueryEngine, text: str) -> list[Any]:
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])
    return [evt async for evt in engine.run(message)]


def _results(engine: QueryEngine) -> list[tuple[str, str]]:
    return [
        (block.tool_call_id, block.content)
        for message in engine.history
        for block in message.content_blocks
        if isinstance(block, ToolResultBlock)
    ]


@pytest.mark.asyncio
async def test_the_serial_dispatch_of_a_turn_goes_through_the_hosts_dispatcher() -> None:
    tool = _WriteTool()
    engine = _engine(_ScriptedLLM([_tool_calls(("c-1", "a"), tool="Write"), _prose("done")]), tool)
    dispatcher = _RecordingDispatcher()
    dispatcher.engine = engine
    engine._tool_dispatcher = dispatcher
    assert engine._tool_dispatcher is dispatcher
    await _run(engine, "read a")
    assert tool.calls == []
    assert dispatcher.calls == ["c-1"]
    # `on_dispatch_start` was the turn's own step (`_durable_dispatch_start`
    # of a call not safe to repeat): the record is in flight when it returns.
    assert dispatcher.started == ["c-1"]
    assert dispatcher.intent_states == [["DISPATCHED"]]
    # The effective policy, the floor merged in.
    assert "Read" in dispatcher.policies[0].forced_pinned
    assert dispatcher.policies[0].forced_pinned != engine.config.tool_visibility_policy.forced_pinned
    assert _results(engine) == [("c-1", "host a")]
    assert engine.open_intents == []


@pytest.mark.asyncio
async def test_every_call_of_a_fanned_out_batch_goes_through_the_hosts_dispatcher() -> None:
    tool = _ReadTool()
    engine = _engine(_ScriptedLLM([_tool_calls(("c-1", "a"), ("c-2", "b")), _prose("done")]), tool)
    dispatcher = _RecordingDispatcher()
    dispatcher.engine = engine
    engine._tool_dispatcher = dispatcher
    await _run(engine, "read a and b")
    assert tool.calls == []
    assert sorted(dispatcher.calls) == ["c-1", "c-2"]
    # `_mark_in_flight` of the drain: every call's record is in flight.
    assert sorted(dispatcher.started) == ["c-1", "c-2"]
    # Reads are safe to repeat, so the batch records nothing up front: each
    # branch records its own call and its start moves that record on. The
    # first branch runs to its first suspension before the second one starts
    # (the pin's gather of tasks), so its start sees its own record alone.
    # Whether the first record is gone by the second start depends on where
    # the first branch waits next: on the pin nowhere, so it is gone
    # (`[["DISPATCHED"], ["DISPATCHED"]]`); here its end is native work the
    # branch is polled again for.
    assert dispatcher.intent_states[0] == ["DISPATCHED"]
    assert len(dispatcher.intent_states) == 2
    assert dispatcher.intent_states[1][-1] == "DISPATCHED"
    assert _results(engine) == [("c-1", "host a"), ("c-2", "host b")]
    assert engine.open_intents == []


@pytest.mark.asyncio
async def test_anything_but_a_tool_dispatcher_is_passed_over_and_del_restores_the_engines_own() -> None:
    tool = _ReadTool()
    engine = _engine(
        _ScriptedLLM([_tool_calls(("c-1", "a")), _prose("done"), _tool_calls(("c-2", "b")), _prose("done")]),
        tool,
    )
    poison = object()
    engine._tool_dispatcher = poison
    await _run(engine, "read a")
    assert tool.calls == [{"path": "a"}]
    dispatcher = _RecordingDispatcher()
    engine._tool_dispatcher = dispatcher
    del engine._tool_dispatcher
    engine.rearm()
    await _run(engine, "read b")
    assert dispatcher.calls == []
    assert tool.calls == [{"path": "a"}, {"path": "b"}]


@pytest.mark.asyncio
async def test_a_rearm_drops_the_hosts_dispatcher() -> None:
    tool = _ReadTool()
    engine = _engine(
        _ScriptedLLM([_tool_calls(("c-1", "a")), _prose("done"), _tool_calls(("c-2", "b")), _prose("done")]),
        tool,
    )
    dispatcher = _RecordingDispatcher()
    engine._tool_dispatcher = dispatcher
    await _run(engine, "read a")
    assert dispatcher.calls == ["c-1"]
    engine.rearm()
    assert not hasattr(engine, "_tool_dispatcher")
    await _run(engine, "read b")
    assert dispatcher.calls == ["c-1"]
    assert tool.calls == [{"path": "b"}]


def test_a_dispatcher_whose_class_has_its_own_cap_is_refused() -> None:
    # Refused where the class is made, before an engine could take it.
    with pytest.raises(UnbuiltError, match=r"_apply_consecutive_error_cap"):
        class _OwnCap(_RecordingDispatcher):
            def _apply_consecutive_error_cap(self, *args, **kwargs):  # type: ignore[no-untyped-def]
                raise AssertionError("never called")


# ---- what the cap reads off the dispatcher, at every application -------------------

from protocore.contracts.resilience import ResilienceErrorClass  # noqa: E402
from protocore.runtime.tool_dispatch import DispatchErrorKind  # noqa: E402
from protocore.contracts.tool_roles import EMPTY_TOOL_ROLE_MAP  # noqa: E402


class _TransportDown:
    """Every failure is the transport being down."""

    def classify_error_text(self, message: str, *, tool_name: str | None = None) -> ResilienceErrorClass:  # noqa: ARG002
        return ResilienceErrorClass.transient_retryable


class _FailingDispatcher(ToolDispatcher):
    """Fails every call; its roles and classifier are plain attributes."""

    # What the pin's constructor would set and the cap reads.
    _roles = EMPTY_TOOL_ROLE_MAP
    _resilience_classifier: Any = None

    def __init__(self) -> None:
        self.calls: list[str] = []

    async def dispatch(self, *, tool_call, ctx, visibility_policy, timeout_seconds, **rest):  # type: ignore[no-untyped-def]  # noqa: ARG002
        self.calls.append(tool_call.id)
        start = rest.get("on_dispatch_start")
        if start is not None:
            await start(tool_call)
        yield DispatchOutcome(
            tool_call=tool_call,
            success=False,
            content="connection refused",
            is_error=True,
            error_kind=DispatchErrorKind.execution,
            approval_required=False,
        )


def _failing_batch() -> _ScriptedLLM:
    return _ScriptedLLM([_tool_calls(("c-1", "a"), ("c-2", "b")), _prose("done")])


@pytest.mark.asyncio
async def test_a_classifier_set_on_the_dispatcher_after_the_assignment_is_the_caps() -> None:
    # The pin reads `self._resilience_classifier` at every application of the
    # replay's cap (`_ensure_tool_dispatcher(engine)._apply_consecutive_error_cap`).
    engine = _engine(_failing_batch(), _ReadTool())
    dispatcher = _FailingDispatcher()
    engine._tool_dispatcher = dispatcher
    dispatcher._resilience_classifier = _TransportDown()
    await _run(engine, "read a and b")
    assert sorted(dispatcher.calls) == ["c-1", "c-2"]
    streak = engine.run_state.consecutive_error
    assert streak.signature == "Read:TRANSPORT_DOWN"
    assert streak.count == 2


@pytest.mark.asyncio
async def test_a_classifier_set_on_the_class_after_the_assignment_is_the_caps() -> None:
    class _Later(_FailingDispatcher):
        pass

    engine = _engine(_failing_batch(), _ReadTool())
    dispatcher = _Later()
    engine._tool_dispatcher = dispatcher
    _Later._resilience_classifier = _TransportDown()
    await _run(engine, "read a and b")
    assert engine.run_state.consecutive_error.signature == "Read:TRANSPORT_DOWN"


@pytest.mark.asyncio
async def test_a_computed_classifier_is_read_at_every_application() -> None:
    class _Computed(_FailingDispatcher):
        held: list[Any] = [None]

        @property  # type: ignore[override]
        def _resilience_classifier(self) -> Any:
            return self.held[0]

    engine = _engine(_failing_batch(), _ReadTool())
    dispatcher = _Computed()
    engine._tool_dispatcher = dispatcher
    # Neither the instance's `__dict__` nor a class changes here.
    dispatcher.held[0] = _TransportDown()
    await _run(engine, "read a and b")
    assert engine.run_state.consecutive_error.signature == "Read:TRANSPORT_DOWN"


@pytest.mark.asyncio
@pytest.mark.parametrize("where", ["instance", "class"])
async def test_a_cap_defined_on_the_dispatcher_after_the_assignment_refuses_the_application(where: str) -> None:
    class _Later(_FailingDispatcher):
        pass

    engine = _engine(_failing_batch(), _ReadTool())
    dispatcher = _Later()
    engine._tool_dispatcher = dispatcher

    def own_cap(*args: Any, **kwargs: Any) -> Any:
        raise AssertionError("the native turn does not call it")

    if where == "instance":
        # Refused at the assignment: the instance never holds it.
        with pytest.raises(UnbuiltError, match=r"_apply_consecutive_error_cap"):
            dispatcher._apply_consecutive_error_cap = own_cap  # type: ignore[method-assign]
        assert "_apply_consecutive_error_cap" not in vars(dispatcher)
        return
    _Later._apply_consecutive_error_cap = own_cap  # type: ignore[method-assign,assignment]
    with pytest.raises(UnbuiltError, match=r"_apply_consecutive_error_cap"):
        await _run(engine, "read a and b")


@pytest.mark.asyncio
async def test_a_dispatcher_nothing_changed_on_is_not_read_again() -> None:
    # Two applications of the cap per run. With nothing changed on the object
    # since it was read, an application asks the host nothing; one change
    # makes one read, at the next application.
    import protocore._rs as rs

    async def calls_into_the_host(change: bool) -> int:
        engine = _engine(_failing_batch(), _ReadTool())
        dispatcher = _FailingDispatcher()
        dispatcher._resilience_classifier = _TransportDown()
        engine._tool_dispatcher = dispatcher
        if change:
            dispatcher.note = "changed"  # type: ignore[attr-defined]
        before = rs.runtime_info()["inline_host_calls"]
        await _run(engine, "read a and b")
        assert engine.run_state.consecutive_error.signature == "Read:TRANSPORT_DOWN"
        return rs.runtime_info()["inline_host_calls"] - before

    unchanged = await calls_into_the_host(change=False)
    changed = await calls_into_the_host(change=True)
    assert changed == unchanged + 1


class _LettingGoDispatcher(_FailingDispatcher):
    """At its first call, lets go of what ``doomed`` holds and collects it."""

    def __init__(self, doomed: list[Any]) -> None:
        super().__init__()
        self.doomed = doomed

    async def dispatch(self, **kwargs):  # type: ignore[no-untyped-def]
        if self.doomed:
            self.doomed.clear()
            import gc

            gc.collect()
        async for item in super().dispatch(**kwargs):
            yield item


@pytest.mark.asyncio
async def test_another_dispatcher_let_go_during_a_turn_does_not_make_this_one_read_again() -> None:
    # Another engine's dispatcher, read (and so watched) by its own turn,
    # is freed while this turn runs, by the collector, as a cycle with its
    # engine, and its class, defined here, with it: nothing this turn reads
    # has changed, so the turn asks the host no more than when nothing is
    # freed.
    import protocore._rs as rs

    async def calls_into_the_host(let_go: bool) -> int:
        class _Local(_FailingDispatcher):
            pass

        other_engine = _engine(_failing_batch(), _ReadTool())
        other = _Local()
        other._resilience_classifier = _TransportDown()
        other.engine = other_engine  # type: ignore[attr-defined]
        other_engine._tool_dispatcher = other
        await _run(other_engine, "read a and b")
        doomed: list[Any] = [other_engine, other, _Local]
        del other_engine, other, _Local
        engine = _engine(_failing_batch(), _ReadTool())
        dispatcher = _LettingGoDispatcher(doomed if let_go else [])
        dispatcher._resilience_classifier = _TransportDown()
        engine._tool_dispatcher = dispatcher
        before = rs.runtime_info()["inline_host_calls"]
        await _run(engine, "read a and b")
        assert engine.run_state.consecutive_error.signature == "Read:TRANSPORT_DOWN"
        assert not doomed or not let_go
        calls = rs.runtime_info()["inline_host_calls"] - before
        doomed.clear()
        return calls

    kept = await calls_into_the_host(let_go=False)
    let_go = await calls_into_the_host(let_go=True)
    assert let_go == kept


@pytest.mark.asyncio
async def test_a_dispatchers_dict_replaced_during_a_turn_is_read_again() -> None:
    # `vars(dispatcher)` swapped for another dict (the old one freed) is a
    # change of what the cap reads: the next application reads the object
    # again and sees the classifier of the new dict.
    class _Swapping(_FailingDispatcher):
        async def dispatch(self, **kwargs):  # type: ignore[no-untyped-def]
            if "_resilience_classifier" not in vars(self):
                self.__dict__ = {"calls": self.calls, "_resilience_classifier": _TransportDown()}
            async for item in super().dispatch(**kwargs):
                yield item

    engine = _engine(_failing_batch(), _ReadTool())
    dispatcher = _Swapping()
    engine._tool_dispatcher = dispatcher
    await _run(engine, "read a and b")
    assert sorted(dispatcher.calls) == ["c-1", "c-2"]
    assert engine.run_state.consecutive_error.signature == "Read:TRANSPORT_DOWN"


@pytest.mark.asyncio
async def test_a_dispatcher_class_changed_past_its_version_tags_is_read_at_every_change() -> None:
    # The interpreter tells a type's watchers of a change only while the
    # type holds a version tag, and from 3.13 a class is given at most 1000
    # of them. Each round reads the dispatcher (the assignment), changes its
    # class, and runs the turn, whose cap must answer from the class as it
    # is now: past the thousandth change too, as the pin reads it.
    class _Churned(_FailingDispatcher):
        pass

    dispatcher = _Churned()
    stale = []
    for change in range(1500):
        down = change % 2 == 0
        engine = _engine(_failing_batch(), _ReadTool())
        engine._tool_dispatcher = dispatcher
        _Churned._resilience_classifier = _TransportDown() if down else None
        await _run(engine, "read a and b")
        if (engine.run_state.consecutive_error.signature == "Read:TRANSPORT_DOWN") != down:
            stale.append(change)
    assert stale == []


@pytest.mark.asyncio
async def test_a_dispatchers_dict_replaced_while_the_old_one_lives_is_read_again() -> None:
    # `vars(dispatcher)` swapped for another dict while something still
    # holds the old one: no watched dictionary has an event, and the next
    # application still reads the classifier of the new dict.
    kept: list = []

    class _Swapping(_FailingDispatcher):
        async def dispatch(self, **kwargs):  # type: ignore[no-untyped-def]
            if "_resilience_classifier" not in vars(self):
                kept.append(vars(self))
                self.__dict__ = {"calls": self.calls, "_resilience_classifier": _TransportDown()}
            async for item in super().dispatch(**kwargs):
                yield item

    engine = _engine(_failing_batch(), _ReadTool())
    dispatcher = _Swapping()
    engine._tool_dispatcher = dispatcher
    await _run(engine, "read a and b")
    assert kept, "the dictionary was not swapped"
    assert sorted(dispatcher.calls) == ["c-1", "c-2"]
    assert engine.run_state.consecutive_error.signature == "Read:TRANSPORT_DOWN"


@pytest.mark.asyncio
async def test_a_dispatcher_given_another_class_during_a_turn_is_read_again() -> None:
    # `dispatcher.__class__ = ...` changes no watched type or dictionary: the
    # next application reads the classifier of the new class, as the pin
    # looks `self._resilience_classifier` up again.
    class _Down(_FailingDispatcher):
        _resilience_classifier = _TransportDown()

    class _Switching(_FailingDispatcher):
        async def dispatch(self, **kwargs):  # type: ignore[no-untyped-def]
            if type(self) is _Switching:
                self.__class__ = _Down
            async for item in _FailingDispatcher.dispatch(self, **kwargs):
                yield item

    engine = _engine(_failing_batch(), _ReadTool())
    dispatcher = _Switching()
    engine._tool_dispatcher = dispatcher
    await _run(engine, "read a and b")
    assert type(dispatcher) is _Down
    assert sorted(dispatcher.calls) == ["c-1", "c-2"]
    assert engine.run_state.consecutive_error.signature == "Read:TRANSPORT_DOWN"
