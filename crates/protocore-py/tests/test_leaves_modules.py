# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The extension's leaf modules against the pin's own, question by question.

Each pin module asked here imports only the standard library or what the
wheel already serves (``protocore.logging_utils``, ``ToolRoleMap``,
pydantic), so it is loaded straight from the pinned checkout under a private
name and asked what the extension's module is asked: constants, the loop
state table, the chain parser, tool arguments, the work ledger, the tree
budget on an event loop, the event bus and the turn envelope.
``PROTOCORE_PINNED_TREE`` names the checkout (the gate sets it); without it
the checkout of ``export/UPSTREAM``'s commit under ``export/pinned/`` is used.
"""
from __future__ import annotations

import asyncio
import dataclasses
import importlib.util
import logging
import os
import sys
from pathlib import Path

import pytest

import protocore.constants as constants
import protocore.events as events
import protocore.runtime.chain_parser as chain_parser
import protocore.runtime.error_kinds as error_kinds
import protocore.runtime.loop_state as loop_state
import protocore.runtime.run_work_budget as run_work_budget
import protocore.runtime.subagent_budget as subagent_budget
import protocore.runtime.tool_arguments as tool_arguments
from protocore.contracts.tool_roles import ToolArgumentSlot, ToolRoleMap
from protocore.runtime.events import EventType, InMemoryTurnEventBuffer, TurnEvent
from protocore.runtime.loop_state import LoopState


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _load(relative: str):
    source = _pinned_tree() / "protocore" / relative
    assert source.is_file(), f"the pin's {relative} is not at {source}; set PROTOCORE_PINNED_TREE"
    name = "_pinned_" + relative.replace("/", "_").removesuffix(".py")
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _outcome(call, *args, **kwargs):
    """What a call answered: its value, or the type and text of its error."""
    try:
        return ("ok", call(*args, **kwargs))
    except Exception as exc:  # noqa: BLE001 - the comparison is the point
        return ("raised", type(exc).__name__, str(exc))


# ---- constants -------------------------------------------------------------


def test_every_constant_is_the_pins() -> None:
    ref = _load("constants.py")
    for name in ref.__all__:
        assert getattr(constants, name) == getattr(ref, name), name
        assert type(getattr(constants, name)) is type(getattr(ref, name)), name
    assert error_kinds.INTERNAL_ERROR_KIND == _load("runtime/error_kinds.py").INTERNAL_ERROR_KIND
    assert events.TOOL_TRANSPORT_EVENT_FIELD == "transport"


# ---- loop state -------------------------------------------------------------


def test_the_transition_table_is_the_pins() -> None:
    ref = _load("runtime/loop_state.py")
    for a in LoopState:
        for b in LoopState:
            mine = _outcome(loop_state.assert_transition, a, b)
            theirs = _outcome(ref.assert_transition, a, b)
            assert mine[0] == theirs[0], (a, b)
            if mine[0] == "raised":
                assert mine[2] == theirs[2]
    assert loop_state.TERMINAL_STATES == ref.TERMINAL_STATES
    assert all(type(s) is LoopState for s in loop_state.TERMINAL_STATES)
    assert loop_state._VALID_TRANSITIONS == ref._VALID_TRANSITIONS
    assert set(loop_state._VALID_TRANSITIONS) == set(LoopState)


def test_states_are_looked_up_by_value_as_the_pin_does() -> None:
    ref = _load("runtime/loop_state.py")
    for value in ["running", "completed", "nope", 3, None, ("x",)]:
        assert loop_state.is_terminal(value) == ref.is_terminal(value), value
    with pytest.raises(TypeError):
        loop_state.is_terminal(["completed"])
    with pytest.raises(TypeError):
        ref.is_terminal(["completed"])
    loop_state.assert_transition("running", "completed")
    ref.assert_transition("running", "completed")
    # A plain string has no ``.value``: the error's constructor fails alike.
    assert _outcome(loop_state.assert_transition, "completed", "running")[1] == "AttributeError"
    assert _outcome(ref.assert_transition, "completed", "running")[1] == "AttributeError"
    with pytest.raises(loop_state.InvalidStateTransitionError) as caught:
        loop_state.assert_transition(LoopState.FAILED, LoopState.RUNNING)
    assert caught.value.from_state is LoopState.FAILED
    assert caught.value.to_state is LoopState.RUNNING
    assert str(caught.value) == "invalid LoopState transition: failed → running"


def test_awaiting_needs_a_recorded_wait() -> None:
    ref = _load("runtime/loop_state.py")
    cases = [(LoopState.AWAITING, 0), (LoopState.AWAITING, -2), (LoopState.AWAITING, 1),
             (LoopState.AWAITING, 10 ** 30), (LoopState.AWAITING, -(10 ** 30)),
             (LoopState.AWAITING, 0.5), (LoopState.RUNNING, 0), ("awaiting", 0)]
    for state, pending in cases:
        # Identity with each module's own member, as the reference tests it.
        their_state = ref.LoopState(state.value) if isinstance(state, LoopState) else state
        mine = _outcome(loop_state.assert_awaiting_is_witnessed, state, pending)
        theirs = _outcome(ref.assert_awaiting_is_witnessed, their_state, pending)
        assert mine == theirs, (state, pending)
    with pytest.raises(loop_state.UnwitnessedAwaitError):
        loop_state.assert_awaiting_is_witnessed(LoopState.AWAITING, 0)


# ---- chain parser ----------------------------------------------------------

COMMANDS = [
    "", "   ", "ls -la", "ls | grep foo", "foo && bar || baz", "a; b; c", "echo $(id)",
    "echo `whoami`", 'echo "a | b"', "echo 'a | b'", 'cat "$(rm -rf /)"', 'echo "`whoami`"',
    "echo '$(rm -rf /)'", 'echo "$(id) | x"', r"echo a\|b", "echo $(a $(b) c) && d",
    "x ||| y", "a;;b", "echo $(unclosed", "echo `unclosed", "\x1c ls \x1f", "a&b", "|lead",
    "trail;", "ünï | cödé", 'say "it\'s" | wc', "a\\", "$(", "``",
]


def _shape(segment) -> tuple:
    op = segment.leading_op
    return (segment.raw, segment.substitutions, None if op is None else op.value)


def test_the_parser_splits_as_the_pin_does() -> None:
    ref = _load("runtime/chain_parser.py")
    for command in COMMANDS:
        mine = chain_parser.parse_chain(command)
        theirs = ref.parse_chain(command)
        assert type(mine) is list
        assert [_shape(s) for s in mine] == [_shape(s) for s in theirs], command
        for segment in mine:
            op = segment.leading_op
            assert op is None or op is chain_parser.ChainOperator(op.value)
    assert chain_parser._TWO_CHAR_OPS == ref._TWO_CHAR_OPS
    assert chain_parser._ONE_CHAR_OPS == ref._ONE_CHAR_OPS
    assert chain_parser.parse_chain(None) == ref.parse_chain(None) == []


def test_a_segment_is_a_frozen_record() -> None:
    ref = _load("runtime/chain_parser.py")
    seg = chain_parser.CommandSegment("ls", ("id",), chain_parser.ChainOperator.PIPE)
    theirs = ref.CommandSegment("ls", ("id",), chain_parser.ChainOperator.PIPE)
    assert repr(seg) == repr(theirs)
    assert seg == chain_parser.CommandSegment("ls", ("id",), chain_parser.ChainOperator.PIPE)
    assert seg != chain_parser.CommandSegment("ls")
    assert hash(seg) == hash(chain_parser.CommandSegment("ls", ("id",), chain_parser.ChainOperator.PIPE))
    assert chain_parser.CommandSegment("x").substitutions == ()
    assert chain_parser.CommandSegment("x").leading_op is None
    with pytest.raises(dataclasses.FrozenInstanceError):
        seg.raw = "rm"
    assert chain_parser.CommandSegment.__match_args__ == ref.CommandSegment.__match_args__
    assert (seg == theirs) is False and (theirs == seg) is False


# ---- tool arguments --------------------------------------------------------


def test_tool_arguments_read_as_the_pins() -> None:
    ref = _load("runtime/tool_arguments.py")
    maps = [
        ToolRoleMap(),
        ToolRoleMap.declare({}, argument_aliases={"path": ["file_path"], "shell_command": ["cmd", "command"]}),
    ]
    arguments = [
        {"path": "/a", "file_path": "/b"}, {"path": "", "file_path": "/b"}, {"file_path": ""},
        {"cmd": "", "command": "ls"}, {"command": 3}, ["path"], None, {},
    ]
    slots = list(ToolArgumentSlot) + ["path", "nope"]
    for roles in maps:
        for slot in slots:
            assert _outcome(tool_arguments.argument_names, slot, roles=roles) == \
                _outcome(ref.argument_names, slot, roles=roles), (slot, roles)
            for args in arguments:
                for name in ("string_argument", "present_string_argument"):
                    mine = _outcome(getattr(tool_arguments, name), args, slot, roles=roles)
                    theirs = _outcome(getattr(ref, name), args, slot, roles=roles)
                    assert mine == theirs, (name, args, slot)
    assert tool_arguments._PATH_ARG_KEYS == ref._PATH_ARG_KEYS


def test_tool_arguments_ask_a_foreign_map_its_aliases() -> None:
    class Roles:
        def aliases(self, slot):
            return ("p",) if slot == "content" else ()

    assert tool_arguments.argument_names(ToolArgumentSlot.content, roles=Roles()) == ("p",)
    assert tool_arguments.argument_names(ToolArgumentSlot.path, roles=Roles()) == ("path", "file_path")
    assert tool_arguments.string_argument({"p": "x"}, ToolArgumentSlot.content, roles=Roles()) == "x"


# ---- run work ledger --------------------------------------------------------


def _grant_shape(grant) -> tuple:
    return (grant.requested, grant.granted, grant.reason, grant.remaining, grant.refused,
            grant.fully_granted, repr(grant))


def test_the_ledger_answers_as_the_pins() -> None:
    ref = _load("runtime/run_work_budget.py")
    for module in (run_work_budget, ref):
        assert module.SUBAGENT_RUN_BUDGET_SHORT == "subagent_run_budget_short"
    mine = run_work_budget.RunWorkLedger(max_child_runs=3, max_tokens=50)
    theirs = ref.RunWorkLedger(max_child_runs=3, max_tokens=50)
    script = [("reserve", 2, "a"), ("reserve", 2, None), ("reserve", 2, "a"), ("charge", 30, 30),
              ("reserve", 1, "b"), ("reserve", 0, None)]
    for op, n, call_id in script:
        if op == "reserve":
            assert _grant_shape(mine.reserve_child_runs(n, call_id=call_id)) == \
                _grant_shape(theirs.reserve_child_runs(n, call_id=call_id))
        else:
            mine.charge_tokens(input_tokens=n, output_tokens=call_id)
            theirs.charge_tokens(input_tokens=n, output_tokens=call_id)
        assert mine.to_snapshot() == theirs.to_snapshot()
        assert mine.spent_summary() == theirs.spent_summary()
        assert mine.delegation_refusal_reason() == theirs.delegation_refusal_reason()
        assert mine.remaining_child_runs == theirs.remaining_child_runs
        assert mine.unlimited == theirs.unlimited
    data = {"max_child_runs": True, "max_tokens": 5, "child_runs_started": 7,
            "tokens_charged": -1, "charged_call_ids": ["z", 1, "y"]}
    assert run_work_budget.RunWorkLedger.from_snapshot(data).to_snapshot() == \
        ref.RunWorkLedger.from_snapshot(data).to_snapshot()
    for value in [True, False, -1, 0, 9, 2.0, "3", None]:
        assert run_work_budget._as_count(value) == ref._as_count(value), value

    class Rc:
        max_subagent_runs_per_tree = "4"

    assert run_work_budget.mint_run_work_ledger(Rc()).to_snapshot() == \
        ref.mint_run_work_ledger(Rc()).to_snapshot()
    assert run_work_budget.mint_run_work_ledger(object()).unlimited


def test_a_grant_is_a_frozen_record() -> None:
    ref = _load("runtime/run_work_budget.py")
    mine = run_work_budget.ChildRunGrant(requested=2, granted=0, reason="r")
    theirs = ref.ChildRunGrant(requested=2, granted=0, reason="r")
    assert _grant_shape(mine) == _grant_shape(theirs)
    assert mine == run_work_budget.ChildRunGrant(2, 0, "r", 0)
    assert hash(mine) == hash(run_work_budget.ChildRunGrant(2, 0, "r", 0))
    with pytest.raises(dataclasses.FrozenInstanceError):
        mine.granted = 2


# ---- tree budget -------------------------------------------------------------


async def _scenario(module, cap: int, in_use: int) -> list:
    budget = module.SubagentTreeBudget(cap, in_use=in_use)
    seen = []
    holders = []

    async def child(tag: str) -> None:
        permit = await budget.acquire()
        holders.append(tag)
        await asyncio.sleep(0)
        await permit.release_while_waiting()
        await asyncio.sleep(0)
        await permit.reacquire()
        await permit.reacquire()
        holders.append(tag + "+")
        await permit.release()
        await permit.release()

    tasks = [asyncio.get_running_loop().create_task(child(t)) for t in "abcd"]
    waiter = asyncio.ensure_future(budget.acquire())
    await asyncio.sleep(0)
    waiter.cancel()
    for _ in range(12):
        await asyncio.sleep(0)
        seen.append((list(holders), budget.in_use))
    await asyncio.gather(*tasks, return_exceptions=True)
    (outcome,) = await asyncio.gather(waiter, return_exceptions=True)
    seen.append(("cancelled", isinstance(outcome, asyncio.CancelledError)))
    if not isinstance(outcome, BaseException):
        await outcome.release()
    held = [await budget.acquire() for _ in range(max(cap - in_use, 1))]
    if cap > 0:
        with pytest.raises(TimeoutError):
            await asyncio.wait_for(budget.acquire(), timeout=0.05)
    seen.append(("full", budget.in_use, budget._semaphore is None or budget._semaphore.locked()))
    for permit in held:
        await permit.release()
    seen.append(("end", budget.in_use, budget.capacity, budget.unlimited))
    return seen


@pytest.mark.parametrize("cap,in_use", [(1, 0), (2, 0), (3, 1), (0, 0)])
def test_the_tree_budget_schedules_as_the_pins(cap: int, in_use: int) -> None:
    ref = _load("runtime/subagent_budget.py")
    assert asyncio.run(_scenario(subagent_budget, cap, in_use)) == \
        asyncio.run(_scenario(ref, cap, in_use))
    assert subagent_budget._UNLIMITED_TREE_CAP == ref._UNLIMITED_TREE_CAP


def test_the_budget_semaphore_is_visible() -> None:
    async def run() -> tuple:
        budget = subagent_budget.SubagentTreeBudget(1)
        free = budget._semaphore.locked()
        permit = await budget.acquire()
        taken = budget._semaphore.locked()
        budget._in_use = 4
        await permit.release()
        return free, taken, budget.in_use, subagent_budget.SubagentTreeBudget(0)._semaphore

    assert asyncio.run(run()) == (False, True, 3, None)


def test_a_permit_method_does_nothing_until_awaited() -> None:
    async def run() -> int:
        budget = subagent_budget.SubagentTreeBudget(1)
        permit = await budget.acquire()
        pending = permit.release()
        before = budget.in_use
        await pending
        return before * 10 + budget.in_use

    assert asyncio.run(run()) == 10


# ---- event bus -------------------------------------------------------------


async def _bus_scenario(bus_type, name_type, caplog_records: list) -> list:
    bus = bus_type()
    seen = []

    def sync_handler(payload):
        seen.append(("sync", dict(payload)))

    async def async_handler(payload):
        await asyncio.sleep(0)
        seen.append(("async", dict(payload)))

    def bad(payload):
        raise RuntimeError("boom")

    async def bad_async(payload):
        await asyncio.sleep(0)
        raise ValueError("late")

    class Equal:
        def __eq__(self, other):
            return isinstance(other, Equal)

        __hash__ = None

        def __call__(self, payload):
            seen.append(("equal", None))

    for handler in (sync_handler, bad, async_handler, bad_async, Equal()):
        bus.subscribe(name_type.tool_call_start, handler)
    seen.append(bus.subscriber_count(name_type.tool_call_start))
    coro = bus.publish(name_type.tool_call_start, {"x": 1})
    bus.subscribe(name_type.tool_call_start, sync_handler)  # after the call, before the first step
    await coro
    seen.append(bus.unsubscribe(name_type.tool_call_start, Equal()))
    seen.append(bus.unsubscribe(name_type.tool_call_start, Equal()))
    seen.append(bus.unsubscribe("tool_call_start", sync_handler))
    seen.append(bus.subscriber_count("tool_call_start"))
    await asyncio.gather(*[bus.publish(name_type.turn_end, {"i": i}) for i in range(3)])
    return seen


def test_the_bus_fans_out_as_the_pins(caplog: pytest.LogCaptureFixture) -> None:
    ref = _load("events.py")
    with caplog.at_level(logging.WARNING):
        mine = asyncio.run(_bus_scenario(events.EventBus, events.EventName, []))
        mine_logs = [(r.levelno, r.getMessage().split(" (handler=")[0], r.exc_info[0].__name__)
                     for r in caplog.records]
        caplog.clear()
        theirs = asyncio.run(_bus_scenario(ref.EventBus, ref.EventName, []))
        their_logs = [(r.levelno, r.getMessage().split(" (handler=")[0], r.exc_info[0].__name__)
                      for r in caplog.records]
    assert mine == theirs
    assert mine_logs == their_logs
    assert [m[2] for m in mine_logs] == ["RuntimeError", "ValueError"]


def test_a_cancellation_goes_through_the_bus() -> None:
    async def run() -> str:
        bus = events.EventBus()
        started = asyncio.Event()

        async def slow(payload):
            started.set()
            await asyncio.sleep(10)

        bus.subscribe(events.EventName.error, slow)
        task = asyncio.ensure_future(bus.publish(events.EventName.error, {}))
        await started.wait()
        task.cancel()
        try:
            await task
        except asyncio.CancelledError:
            return "cancelled"
        return "finished"

    assert asyncio.run(run()) == "cancelled"


# ---- turn events -------------------------------------------------------------


def test_the_turn_envelope_is_the_pins_model() -> None:
    ref = _load("runtime/events/envelope.py")
    payload = {"text": "hi", "n": (1, 2)}
    mine = TurnEvent(type=EventType.CONTENT_BLOCK_DELTA, run_id="r", payload=payload)
    theirs = ref.TurnEvent(type=EventType.CONTENT_BLOCK_DELTA, run_id="r", payload=payload)
    assert mine.type is EventType.CONTENT_BLOCK_DELTA
    assert mine.payload == theirs.payload
    assert mine.schema_version == theirs.schema_version == 1
    assert len(mine.id) == 36 and mine.id != TurnEvent(type="heartbeat", run_id="r").id
    assert abs(mine.server_ts_ms - theirs.server_ts_ms) < 60_000
    skip = {"id", "server_ts_ms"}
    assert mine.model_dump(exclude=skip) == theirs.model_dump(exclude=skip)
    assert mine.model_dump(exclude=skip, mode="json") == theirs.model_dump(exclude=skip, mode="json")
    with pytest.raises(Exception) as mine_error:
        mine.run_id = "other"
    with pytest.raises(Exception) as their_error:
        theirs.run_id = "other"
    assert type(mine_error.value).__name__ == type(their_error.value).__name__
    from pydantic import ValidationError

    with pytest.raises(ValidationError):
        TurnEvent(type="no_such_type", run_id="r")
    with pytest.raises(ValidationError):
        TurnEvent(type="heartbeat")
    assert TurnEvent.model_fields.keys() == ref.TurnEvent.model_fields.keys()


def test_a_turn_event_without_a_payload_holds_an_empty_dict_as_the_pins() -> None:
    ref = _load("runtime/events/envelope.py")
    mine = TurnEvent(type=EventType.HEARTBEAT, run_id="r")
    theirs = ref.TurnEvent(type=EventType.HEARTBEAT, run_id="r")
    assert mine.payload == theirs.payload == {}
    assert type(mine.payload) is dict
    assert not mine.payload and "x" not in mine.payload
    # The factory builds one per instance, not one shared by all.
    assert mine.payload is not TurnEvent(type=EventType.HEARTBEAT, run_id="r").payload
    skip = {"id", "server_ts_ms"}
    assert mine.model_dump(exclude=skip) == theirs.model_dump(exclude=skip)
    assert mine.model_dump(exclude=skip, mode="json") == theirs.model_dump(exclude=skip, mode="json")
    assert mine.model_dump(exclude_unset=True) == theirs.model_dump(exclude_unset=True)
    assert TurnEvent.model_validate({"type": "heartbeat", "run_id": "r"}).payload == {}
    field, pinned = TurnEvent.model_fields["payload"], ref.TurnEvent.model_fields["payload"]
    assert field.default_factory is pinned.default_factory is dict
    assert field.get_default() is pinned.get_default()
    assert field.get_default(call_default_factory=True) == {}


def test_the_buffer_keeps_order() -> None:
    buffer = InMemoryTurnEventBuffer()
    for kind in (EventType.MESSAGE_START, EventType.MESSAGE_STOP):
        buffer.append(TurnEvent(type=kind, run_id="r"))
    assert buffer.types() == ["message_start", "message_stop"]
    assert isinstance(buffer.events, tuple) and len(buffer.events) == 2
    buffer.clear()
    assert buffer.types() == [] and buffer.events == ()
