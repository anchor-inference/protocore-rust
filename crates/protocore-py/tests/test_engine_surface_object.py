# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The engine as a Python object: config, ports, host attributes, stop()."""
from __future__ import annotations

import asyncio
import copy
import dataclasses
import inspect

import pytest

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.query_engine import (
    REASONING_EFFORTS,
    RUN_MODES,
    QueryEngine,
    QueryEngineConfig,
)
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _config(**overrides):
    fields = {
        "run_id": "run-1",
        "tenant_id": "t",
        "session_id": "s",
        "model_name": "m",
        "rc": LoopConstants(model_context_window=4096),
    }
    fields.update(overrides)
    return QueryEngineConfig(**fields)


def _engine(**overrides) -> QueryEngine:
    overrides.setdefault("llm_provider", InMemoryLLMProvider())
    return QueryEngine(
        config=_config(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        **overrides,
    )


def test_engine_class_is_the_native_core() -> None:
    assert rs.QueryEngineCore in QueryEngine.__mro__
    assert QueryEngine.__module__ == "protocore.runtime.query_engine"
    assert inspect.isasyncgenfunction(QueryEngine.run)
    assert RUN_MODES == ("direct", "deep")
    assert "ultra" in REASONING_EFFORTS


def test_config_is_a_frozen_dataclass() -> None:
    cfg = _config()
    assert dataclasses.is_dataclass(cfg)
    assert dataclasses.fields(QueryEngineConfig)[0].name == "run_id"
    assert cfg.root_run_id == "run-1"
    with pytest.raises(dataclasses.FrozenInstanceError):
        cfg.run_mode = "deep"
    object.__setattr__(cfg, "run_mode", "deep")
    assert cfg.run_mode == "deep"
    assert cfg.__dict__["run_mode"] == "deep"
    changed = dataclasses.replace(cfg, model_name="other")
    assert changed.model_name == "other" and changed.run_id == "run-1"
    assert changed != cfg and _config() == _config()
    # The pin keeps tool_group_loads as a mappingproxy: no hash, no copy.
    with pytest.raises(TypeError):
        hash(_config())
    with pytest.raises(TypeError):
        copy.deepcopy(_config())
    shallow = copy.copy(_config())
    assert shallow == _config() and shallow is not _config()
    with pytest.raises(ValueError, match="run_mode must be one of"):
        _config(run_mode="sideways")
    with pytest.raises(ValueError, match="parent_run_id and subagent_id"):
        _config(root_run_id="root", parent_run_id="p")


def test_ports_are_reassignable_and_keep_identity() -> None:
    engine = _engine()
    other = InMemoryLLMProvider()
    engine.llm = other
    assert engine.llm is other
    assert engine.compaction_llm is not other  # bound at construction, as on the pin
    assert engine.tool_safety_policies is None
    engine.background_pool = None
    assert engine.background_pool is None
    assert engine.rc is engine.config.rc


def test_compaction_provider_and_providers_are_exclusive() -> None:
    with pytest.raises(ValueError, match="not both"):
        _engine(compaction_provider=InMemoryLLMProvider(), compaction_providers=[object()])


def test_host_attributes_set_and_clear_their_bit() -> None:
    engine = _engine()
    assert engine._host_attr_mask == 0
    with pytest.raises(AttributeError):
        engine.persist_history_delta  # noqa: B018 - absent until the host sets it

    async def persist(*_a, **_k):
        return None

    engine.persist_history_delta = persist
    assert engine.persist_history_delta is persist
    assert engine._host_attr_mask != 0
    del engine.persist_history_delta
    assert engine._host_attr_mask == 0
    engine.anything_else = 1
    assert engine.anything_else == 1


def test_a_member_of_the_pin_answers_and_a_stranger_is_an_attribute_error() -> None:
    engine = _engine()
    assert callable(engine._run_outcome)
    with pytest.raises(AttributeError) as raised:
        engine.not_a_member_of_the_engine  # noqa: B018
    assert not isinstance(raised.value, rs.UnbuiltError)


async def test_stop_from_the_driving_task_only_sets_the_flag() -> None:
    engine = _engine()
    engine._current_turn_task = asyncio.current_task()
    engine.stop()
    assert engine.stop_requested is True
    assert engine._stop_requested.is_set()
    await asyncio.sleep(0)  # no cancellation was delivered to this task
    engine._current_turn_task = None
    assert engine._current_turn_task is None


async def test_stop_from_another_task_cancels_the_driving_task() -> None:
    engine = _engine()
    started = asyncio.Event()

    async def stuck() -> None:
        engine._current_turn_task = asyncio.current_task()
        started.set()
        await asyncio.sleep(30)

    task = asyncio.ensure_future(stuck())
    await started.wait()
    engine.stop()
    with pytest.raises(asyncio.CancelledError):
        await task


async def test_stop_requested_wait_wakes_a_waiter() -> None:
    engine = _engine()
    waiter = asyncio.ensure_future(engine._stop_requested.wait())
    await asyncio.sleep(0)
    assert not waiter.done()
    engine.stop()
    assert await asyncio.wait_for(waiter, 1.0) is True
    engine._stop_requested.clear()
    assert engine.stop_requested is False


async def test_run_admits_natively() -> None:
    engine = _engine()
    gen = engine.run(None)
    assert inspect.isasyncgen(gen)
    with pytest.raises(ValueError, match="non-empty history"):
        await gen.__anext__()
    assert engine.turn_count == 0


async def test_run_drives_natively_with_the_consumer_as_the_turn_task() -> None:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    engine = _engine(llm_provider=llm)
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    before = rs.runtime_info()["drives_native"]
    seen = []
    async for event in engine.run(message):
        seen.append(str(event.type))
        assert engine._current_turn_task is asyncio.current_task()
        engine.stop()  # from the driving task: the flag only
    assert seen[:2] == ["state_changed", "hook_fired"]
    assert str(engine.state) == "cancelled"
    assert engine.stop_requested is True
    assert engine.turn_count == 1
    assert engine._current_turn_task is None
    assert rs.runtime_info()["drives_native"] == before + 1


def test_config_normalises_sequences() -> None:
    cfg = _config(loaded_tool_groups=["a"], trimmed_tool_result_ids=["x"])
    assert cfg.loaded_tool_groups == ("a",)
    assert cfg.trimmed_tool_result_ids == ("x",)
    with pytest.raises(TypeError):
        cfg.tool_group_loads["g"] = "eager"


def test_new_without_init_has_no_engine_as_on_the_pin() -> None:
    engine = QueryEngine.__new__(QueryEngine)
    engine.profile_audit = []
    engine.profile_audit.append({"actor": "user"})
    assert engine.profile_audit[0]["actor"] == "user"
    for name in ("llm", "history", "state", "run_state", "turn_count", "_stop_requested", "lanes"):
        with pytest.raises(AttributeError):
            getattr(engine, name)
    assert not hasattr(engine, "config")
    with pytest.raises(RuntimeError, match="did not build"):
        engine.llm = InMemoryLLMProvider()
    # __init__ on it builds the engine, as on the pin.
    built = _engine()
    engine.__init__(
        config=_config(),
        llm_provider=built.llm,
        tool_registry=built.tools,
        event_stream=built.events,
        hook_manager=built.hooks,
        skill_store=built.skills,
        blob_store=built.blobs,
    )
    assert engine.turn_count == 0 and engine.llm is built.llm
    with pytest.raises(RuntimeError, match="already built"):
        engine.__init__(
            config=_config(),
            llm_provider=built.llm,
            tool_registry=built.tools,
            event_stream=built.events,
            hook_manager=built.hooks,
            skill_store=built.skills,
            blob_store=built.blobs,
        )


def test_the_constructor_refuses_as_the_pins_does() -> None:
    with pytest.raises(TypeError, match=r"QueryEngine.__init__\(\) missing 7 required keyword-only"):
        QueryEngine()
    with pytest.raises(TypeError, match="unexpected keyword argument 'nope'"):
        _engine(nope=1)
    with pytest.raises(TypeError, match="positional"):
        QueryEngine(_config())


def test_tool_safety_policies_none_and_empty_are_told_apart() -> None:
    default = _engine()
    empty = _engine(tool_safety_policies=[])
    assert default.tool_safety_policies is None
    assert empty.tool_safety_policies == ()
    if hasattr(default, "_native_tool_safety_policies"):
        assert default._native_tool_safety_policies == (True, 0)
        assert empty._native_tool_safety_policies == (False, 0)
        empty.tool_safety_policies = None
        assert empty._native_tool_safety_policies == (True, 0)


def test_the_tool_shared_state_lock_is_on_the_run_state() -> None:
    engine = _engine()
    lock = engine._tool_shared_state_lock
    assert isinstance(lock, asyncio.Lock)
    assert engine.run_state.tool_shared_state_lock is lock
    assert _engine()._tool_shared_state_lock is not lock


async def _text_turn(engine) -> list[str]:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    engine.llm.queue_response(text="hi there")
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    return [str(event.type) async for event in engine.run(message)]


async def test_a_host_attribute_set_to_none_is_absent() -> None:
    engine = _engine()
    engine.reload_live_control = None
    assert engine._host_attr_mask == 0
    await _text_turn(engine)
    assert str(engine.state) == "completed"


async def test_a_subclass_method_is_a_host_attribute() -> None:
    reloads: list[object] = []

    class Live(QueryEngine):
        async def reload_live_control(self, engine) -> None:
            reloads.append(engine)

    engine = Live(
        config=_config(),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    assert engine._host_attr_mask != 0
    # The turn awaits the class's method with the engine, never skips it.
    await _text_turn(engine)
    assert reloads and all(seen is engine for seen in reloads)
    # The instance's None hides the class's method, as getattr(..., None) does.
    engine.reload_live_control = None
    assert engine._host_attr_mask == 0
    del engine.reload_live_control
    assert engine._host_attr_mask != 0


class _ProbePolicy:
    """A host policy under a core name, at the turn's start."""

    name = "run_ceilings"

    def __init__(self) -> None:
        from protocore.contracts.turn_policy import TurnCoordinate

        self.coordinates = frozenset({TurnCoordinate.turn_start})
        self.seen: list[str] = []

    async def apply(self, turn):
        self.seen.append(str(turn.coordinate))
        return
        yield  # pragma: no cover - an async generator that yields nothing


class _Registry:
    def __init__(self, *policies) -> None:
        self.policies = tuple(policies)


async def test_turn_policies_reach_the_turn() -> None:
    engine = _engine()
    assert engine.turn_policies is None
    probe = _ProbePolicy()
    registry = _Registry(probe)
    engine.turn_policies = registry
    assert engine.turn_policies is registry
    if hasattr(engine, "_native_turn_policies"):
        assert engine._native_turn_policies == 1
    try:
        await _text_turn(engine)
    except rs.UnbuiltError as exc:
        # The turn consulted the policy and stopped at handing it the turn:
        # the TurnContext conversion is another area's.
        assert "TurnContext" in str(exc)
    else:
        assert probe.seen == ["turn_start"]
    engine.turn_policies = None
    if hasattr(engine, "_native_turn_policies"):
        assert engine._native_turn_policies == 0


def test_compaction_providers_wait_for_the_ladder_of_session_compaction() -> None:
    from protocore.runtime.context import session_compaction

    if isinstance(getattr(session_compaction, "SummariserLadder"), type):
        pytest.skip("the session-compaction ladder is built; the engine's wiring is the pin's test")
    with pytest.raises(rs.UnbuiltError, match="session_compaction"):
        _engine(compaction_providers=[object()])


def test_compaction_providers_are_wrapped_as_the_pin_wraps_them(monkeypatch) -> None:
    import weakref

    from protocore.runtime.context import session_compaction

    class Rung:
        def __init__(self, provider, model, label="") -> None:
            self.provider, self.model, self.label = provider, model, label

    class Ladder:
        def __init__(self, rungs, *, fallback, per_call_timeout_seconds=None) -> None:
            self.rungs = tuple(rungs)
            self.fallback = fallback
            self.per_call_timeout_seconds = per_call_timeout_seconds

    def weak_fallback(engine):
        ref = weakref.ref(engine)
        return lambda: ref().llm

    monkeypatch.setattr(session_compaction, "SummariserLadder", Ladder)
    monkeypatch.setattr(session_compaction, "_weak_fallback", weak_fallback)
    cheap = InMemoryLLMProvider()
    engine = _engine(compaction_providers=iter([Rung(cheap, "cheap", "c"), Rung(cheap, "cheaper")]))
    ladder = engine.compaction_llm
    assert isinstance(ladder, Ladder)
    assert ladder.fallback() is engine.llm
    assert ladder.per_call_timeout_seconds == engine.config.rc.compaction_summary_timeout_seconds
    if hasattr(engine, "_native_compaction_rungs"):
        assert engine._native_compaction_rungs == [("cheap", "c"), ("cheaper", "")]


def test_wire_rounds_number_the_turn_id_and_restart_the_blocks() -> None:
    engine = _engine()
    engine.turn_count = 1
    assert engine._wire_round_seq == 0 and engine.turn_id() == "turn-run-1-1"
    assert [engine.next_block_idx(), engine.next_block_idx()] == [0, 1]
    assert engine._block_idx == 2
    engine.begin_wire_round()
    assert engine.turn_id() == "turn-run-1-1-1" and engine.next_block_idx() == 0
    engine.reset_block_idx()
    assert engine._block_idx == 0
    engine._wire_round_seq = 0
    assert engine.turn_id() == "turn-run-1-1"


async def test_the_self_verify_trigger_is_called_with_the_engine_itself() -> None:
    if not hasattr(QueryEngine, "_await_self_verify_trigger"):
        pytest.skip("the trigger probe is in the test build only")
    seen = []

    def trigger(engine):
        seen.append(engine)
        return "check the cited ref"

    engine = _engine()
    engine.config = dataclasses.replace(engine.config, pre_terminal_self_verify_trigger=trigger)
    assert await engine._await_self_verify_trigger() == "check the cited ref"
    assert seen == [engine] and seen[0] is engine

    for declined in (None, "", 0):
        engine.config = dataclasses.replace(
            engine.config, pre_terminal_self_verify_trigger=lambda _e, v=declined: v
        )
        assert await engine._await_self_verify_trigger() is None

    def broken(_engine):
        raise LookupError("no ledger")

    engine.config = dataclasses.replace(engine.config, pre_terminal_self_verify_trigger=broken)
    with pytest.raises(LookupError, match="no ledger"):
        await engine._await_self_verify_trigger()


def test_the_self_verify_trigger_does_not_keep_the_engine_alive() -> None:
    import gc
    import weakref

    engine = _engine()
    engine.config = dataclasses.replace(engine.config, pre_terminal_self_verify_trigger=lambda e: "x")
    ref = weakref.ref(engine)
    del engine
    gc.collect()
    assert ref() is None


async def test_a_method_replaced_on_the_provider_is_called_by_the_next_request() -> None:
    llm = InMemoryLLMProvider()
    engine = _engine(llm_provider=llm)
    seen = []
    original = type(llm).stream_with_tools

    def stream_with_tools(request):
        seen.append(request.model)
        return original(llm, request)

    # Replaced after the engine took the provider, as the pin's tests do.
    engine.llm.stream_with_tools = stream_with_tools
    events = await _text_turn(engine)
    assert seen == ["m"]
    assert "message_stop" in events and str(engine.state) == "completed"
    del engine.llm.stream_with_tools
    assert "stream_with_tools" not in vars(engine.llm)


def test_the_engine_view_is_the_crate_engine_under_the_object() -> None:
    if not hasattr(rs, "_engine_view_probe"):
        pytest.skip("the view probe is in the test build only")
    from protocore.contracts.types import Message, MessageRole, TextBlock

    engine = _engine()
    engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="look")]))
    model, latest, allowlist, same = rs._engine_view_probe(engine)
    assert (model, latest, same) == ("m", "look", True)
    assert allowlist is None
    with pytest.raises(TypeError, match="native QueryEngine"):
        rs._engine_view_probe(object())
    with pytest.raises(AttributeError):
        rs._engine_view_probe(QueryEngine.__new__(QueryEngine))


def test_the_context_manager_is_the_engines_own() -> None:
    from protocore.runtime.context.manager import ContextManager

    engine = _engine()
    manager = engine.context_manager
    assert isinstance(manager, ContextManager)
    assert engine.context_manager is manager
    assert manager.rc is engine.config.rc
    other = _engine().context_manager
    engine.context_manager = other
    assert engine.context_manager is other
    with pytest.raises(rs.UnbuiltError, match="context_manager"):
        engine.context_manager = object()


def test_a_value_a_slot_cannot_hold_is_held_and_refused_on_use() -> None:
    engine = _engine()
    value = object()
    engine._terminal_only_active = value
    assert engine._terminal_only_active is value
    with pytest.raises(rs.UnbuiltError, match="_terminal_only_active"):
        engine.snapshot()
    del engine._terminal_only_active
    assert engine._terminal_only_active is False
    assert isinstance(engine.snapshot(), dict)


def test_a_host_attribute_the_snapshot_cannot_see_is_refused() -> None:
    # The value is held, not left in `__dict__`, and the snapshot that would
    # not carry it refuses loudly until it is gone.
    engine = _engine()
    engine._identical_tool_counts = {"shell:ls": 2}
    assert "_identical_tool_counts" not in engine.__dict__
    assert engine._identical_tool_counts == {"shell:ls": 2}
    assert isinstance(engine.snapshot(), dict)
    engine._identical_tool_counts = ["shell:ls"]
    assert "_identical_tool_counts" not in engine.__dict__
    with pytest.raises(rs.UnbuiltError, match="_identical_tool_counts"):
        engine.snapshot()
    del engine._identical_tool_counts
    assert engine._identical_tool_counts == {"shell:ls": 2}
    assert isinstance(engine.snapshot(), dict)


async def test_query_resets_when_called_and_drives_without_admission() -> None:
    from protocore.contracts.types import Message, MessageRole, TextBlock
    from protocore.runtime.query import _query

    assert not inspect.isasyncgenfunction(_query)
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    engine = _engine(llm_provider=llm)
    engine.history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")]))
    engine._terminal_only_active = True
    turns = rs.runtime_info()["drives_native"]
    gen = _query(engine)
    # The reset is the call's, not the first step's.
    assert engine._terminal_only_active is False
    assert inspect.isasyncgen(gen)
    events = [str(event.type) async for event in gen]
    assert "message_stop" in events
    assert engine._current_turn_task is None
    assert rs.runtime_info()["drives_native"] == turns + 1
    assert engine.history[-1].role == MessageRole.assistant


def test_the_stop_flag_assigned_back_is_kept_and_another_is_refused_loudly() -> None:
    engine = _engine()
    own = engine._stop_requested
    engine._stop_requested = own
    assert engine._stop_requested is own
    # Another flag is held as it is; the native turn reads only its own, so
    # the engine is not used until the held one is gone.
    other = asyncio.Event()
    engine._stop_requested = other
    assert engine._stop_requested is other
    with pytest.raises(rs.UnbuiltError, match="_stop_requested"):
        engine.snapshot()
    del engine._stop_requested
    assert engine._stop_requested is own
