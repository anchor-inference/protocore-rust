# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The wheel's ``HookManager`` with Python handlers.

The registry's contexts, decisions and outcomes are classes of
``protocore.contracts.middleware``; until the extension builds them, these
tests put the pin's own classes in the facade module (the binding reads them
from there on every call). ``PROTOCORE_PINNED_TREE`` names the checkout (the
gate sets it).

What is checked: every scenario the pin played (``export/gate/golden/
hooks.jsonl``) plays the same with Python handlers on the wheel; a handler
runs in the task that awaits ``dispatch``; a cancellation of that task
reaches the handler being awaited and propagates, never a verdict; a
timeout is the host's ``asyncio.wait_for``; ``next_`` awaited twice; the
work's exception comes out of ``next_`` as the very object; a payload JSON
cannot carry is refused; the record helpers are the pin's.
"""
from __future__ import annotations

import asyncio
import contextvars
import importlib.util
import json
import os
import sys
from pathlib import Path

import pytest

import protocore.contracts.middleware as facade_middleware
from protocore.contracts.types import HookEvent
from protocore.hooks import manager as wheel_manager
from protocore.hooks import HookManager, refuse_lifecycle_when_disabled

ROOT = Path(__file__).resolve().parents[3]
GOLDEN = ROOT / "export" / "gate" / "golden" / "hooks.jsonl"
NAMES = (
    "ANY_SCOPE", "LifecycleContext", "LifecycleDecision", "LifecycleDisposer", "LifecycleFailure",
    "LifecycleOutcome", "LifecycleRegistration", "LifecycleScope", "LifecycleVerdict", "RegistrationKind",
)


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _load(relative: str, name: str):
    source = _pinned_tree() / "protocore" / relative
    assert source.is_file(), f"the pin's {relative} is not at {source}; set PROTOCORE_PINNED_TREE"
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


@pytest.fixture
def mw(monkeypatch):
    """The pin's middleware classes, in the facade module."""
    pinned = _load("contracts/middleware.py", "_pinned_contracts_middleware")
    for name in NAMES:
        monkeypatch.setattr(facade_middleware, name, getattr(pinned, name))
    return pinned


@pytest.fixture
def pinned_manager(mw):
    return _load("hooks/manager.py", "_pinned_hooks_manager")


def _ctx(mw, point=HookEvent.pre_tool_use, **payload):
    return mw.LifecycleContext(point=point, run_id="run-1", session_id="sess-1", tenant_id="tenant-1",
                               payload=payload)


# --- the pin's scenarios ---------------------------------------------------------

ERRORS = {"RuntimeError": RuntimeError, "ValueError": ValueError, "KeyboardInterrupt": KeyboardInterrupt,
          "CancelledError": asyncio.CancelledError}


def _value(mw, spec):
    if spec is None:
        return None
    (tag, body), = spec.items()
    return {"decision": lambda: mw.LifecycleDecision(**body), "verdict": lambda: mw.LifecycleVerdict(body),
            "str": lambda: body, "int": lambda: body, "map": lambda: dict(body)}[tag]()


def _handler(mw, owner, script, trace, around):
    async def run(ctx, next_=None):
        i = 0
        while i < len(script):
            step = script[i]
            i += 1
            if step[0] == "record":
                trace.append(f"{owner}:{json.dumps(ctx.payload, sort_keys=True)}")
            elif step[0] == "sleep":
                await asyncio.sleep(step[1])
            elif step[0] == "next":
                passed = ctx if len(step) == 1 else ctx.with_payload(step[1])
                try:
                    out = await next_(passed)
                    trace.append(f"{owner}:next->{out.verdict.value}")
                except BaseException as exc:  # noqa: BLE001
                    trace.append(f"{owner}:next!{type(exc).__name__}")
                    if i < len(script) and script[i][0] == "swallow":
                        i += 1
                        continue
                    raise
            elif step[0] == "return":
                return _value(mw, step[1])
            elif step[0] == "raise":
                raise ERRORS[step[1]]("boom")
        return None

    if around:
        return lambda ctx, next_: run(ctx, next_)
    return lambda ctx: run(ctx)


CASES = [json.loads(line) for line in GOLDEN.read_text(encoding="utf-8").splitlines()]


@pytest.mark.parametrize("case", CASES, ids=[c["case"] for c in CASES])
async def test_every_scenario_of_the_pin_plays_the_same(mw, case) -> None:
    manager = HookManager()
    trace: list[str] = []
    for reg in case["registrations"]:
        kind = mw.RegistrationKind(reg["kind"])
        manager.register(
            HookEvent(reg["point"]), kind,
            _handler(mw, reg["owner"], reg["script"], trace, kind is mw.RegistrationKind.around),
            owner=reg["owner"],
            scope=mw.LifecycleScope(**reg["scope"]) if reg.get("scope") is not None else None,
            priority=reg.get("priority", 100), timeout_s=reg.get("timeout_s"),
        )
    ctx = mw.LifecycleContext(**case["context"])
    try:
        if case["op"] == "dispatch":
            outcome = await manager.dispatch(ctx)
        else:
            outcome = await manager.around(ctx, _handler(mw, "work", case["work"], trace, False))
        assert type(outcome) is mw.LifecycleOutcome
        result = outcome.model_dump(mode="json")
    except BaseException as exc:  # noqa: BLE001
        result = {"raised": type(exc).__name__}
    assert result == case["result"]
    assert trace == case["trace"]


# --- the host's side ------------------------------------------------------------------

async def test_a_handler_runs_in_the_awaiting_task_with_its_context(mw) -> None:
    var = contextvars.ContextVar("var", default="unset")
    seen = []
    manager = HookManager()

    async def observe(_ctx):
        seen.append((asyncio.current_task(), var.get()))

    def decide(_ctx):
        seen.append((asyncio.current_task(), var.get()))
        return mw.LifecycleVerdict.allow

    manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.observe, observe, owner="o")
    manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.decide, decide, owner="d")
    var.set("mine")
    outcome = await manager.dispatch(_ctx(mw))
    assert outcome.allowed
    me = asyncio.current_task()
    assert seen == [(me, "mine"), (me, "mine")]


async def test_a_cancellation_reaches_the_handler_and_is_never_a_verdict(mw) -> None:
    started = asyncio.Event()
    cleaned = []
    manager = HookManager()

    async def slow(_ctx):
        started.set()
        try:
            await asyncio.sleep(10)
        finally:
            cleaned.append("finally")

    later = []
    manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.decide, slow, owner="slow")
    manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.decide, lambda c: later.append(1),
                     owner="later", priority=200)
    task = asyncio.ensure_future(manager.dispatch(_ctx(mw)))
    await started.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert cleaned == ["finally"]
    assert later == []
    assert task.cancelled()


async def test_a_cancellation_inside_an_around_chain_unwinds_it(mw) -> None:
    started = asyncio.Event()
    seen = []
    manager = HookManager()

    async def outer(ctx, next_):
        try:
            return await next_(ctx)
        except asyncio.CancelledError:
            seen.append("outer saw it")
            raise

    async def work(_ctx):
        started.set()
        await asyncio.sleep(10)

    manager.register(HookEvent.tool_execute, mw.RegistrationKind.around, outer, owner="outer")
    task = asyncio.ensure_future(manager.around(_ctx(mw, HookEvent.tool_execute), work))
    await started.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert seen == ["outer saw it"]


async def test_the_timeout_is_the_hosts_wait_for(mw) -> None:
    manager = HookManager()

    async def slow(_ctx):
        await asyncio.sleep(10)

    manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.decide, slow, owner="slow", timeout_s=0.01)
    manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.decide, lambda c: None, owner="sync",
                     timeout_s=0.0)
    outcome = await manager.dispatch(_ctx(mw))
    assert outcome.reason == "slow: timed out"
    assert outcome.failures[0].isolated is False


async def test_the_works_own_exception_comes_out_of_next(mw) -> None:
    manager = HookManager()
    boom = RuntimeError("the tool broke")
    caught = []

    async def wrapper(ctx, next_):
        try:
            await next_(ctx)
        except RuntimeError as exc:
            caught.append(exc)
            raise

    async def work(_ctx):
        raise boom

    manager.register(HookEvent.tool_execute, mw.RegistrationKind.around, wrapper, owner="w")
    outcome = await manager.around(_ctx(mw, HookEvent.tool_execute), work)
    assert caught == [boom]
    assert outcome.verdict is mw.LifecycleVerdict.deny
    assert outcome.reason == "w: RuntimeError: the tool broke"

    empty = HookManager()
    with pytest.raises(RuntimeError) as raised:
        await empty.around(_ctx(mw, HookEvent.tool_execute), work)
    assert raised.value is boom


async def test_next_may_be_awaited_twice_and_returns_the_inner_outcome(mw) -> None:
    manager = HookManager()
    ran = []
    outcomes = []

    async def twice(ctx, next_):
        outcomes.append(await next_(ctx))
        outcomes.append(await next_(ctx.with_payload({"again": True})))

    async def work(ctx):
        ran.append(dict(ctx.payload))

    manager.register(HookEvent.tool_execute, mw.RegistrationKind.around, twice, owner="t")
    outcome = await manager.around(_ctx(mw, HookEvent.tool_execute, n=1), work)
    assert ran == [{"n": 1}, {"again": True}]
    assert [type(o) for o in outcomes] == [mw.LifecycleOutcome, mw.LifecycleOutcome]
    assert outcome.payload == {"again": True}


async def test_a_payload_json_cannot_carry_is_refused(mw) -> None:
    manager = HookManager()
    with pytest.raises(TypeError, match="cannot carry"):
        await manager.dispatch(_ctx(mw, obj=object()))


async def test_registrations_hand_back_the_objects_they_were_made_with(mw) -> None:
    manager = HookManager()

    def handler(_ctx):
        return None

    scope = mw.LifecycleScope(run_id="run-1")
    dispose = manager.register(HookEvent.post_tool_use, mw.RegistrationKind.observe, handler, owner="a",
                               scope=scope, priority=7, timeout_s=1.5)
    manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.notify, handler, owner="b")
    [first, second] = manager.registrations()
    assert (first.point, first.handler, first.scope, first.priority, first.timeout_s, first.seq) == (
        HookEvent.post_tool_use, handler, scope, 7, 1.5, 0)
    assert second.scope is mw.ANY_SCOPE
    assert manager.points() == (HookEvent.post_tool_use, HookEvent.pre_tool_use)
    assert repr(dispose) == "<LifecycleDisposer a@post_tool_use live>"
    assert dispose() is True and dispose() is False
    assert manager.owners() == ("b",)
    with pytest.raises(ValueError, match="registration_requires_owner"):
        manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.observe, handler, owner="")


def test_the_record_helpers_are_the_pins(mw, pinned_manager) -> None:
    reg = mw.LifecycleRegistration(point=HookEvent.pre_tool_use, kind=mw.RegistrationKind.transform,
                                   owner="r", handler=lambda c: None)
    for exc in (RuntimeError("x"), TimeoutError(), KeyboardInterrupt(), asyncio.CancelledError("c")):
        assert wheel_manager._failure(reg, exc) == pinned_manager._failure(reg, exc)
    for raw in (17, object(), [1], {"a": 1}):
        assert wheel_manager._unreadable(reg, raw) == pinned_manager._unreadable(reg, raw)
    for kind in mw.RegistrationKind:
        reg_k = mw.LifecycleRegistration(point=HookEvent.pre_tool_use, kind=kind, owner="r", handler=None)
        for raw in (None, "deny", "maybe", mw.LifecycleVerdict.fail_run, {"k": [1]},
                    mw.LifecycleDecision(reason="x"), 3):
            assert wheel_manager._read_decision(reg_k, raw) == pinned_manager._read_decision(reg_k, raw)
    ctx = _ctx(mw, a=1)
    assert wheel_manager.point_payload_unchanged(ctx) == {"a": 1}
    with pytest.raises(ValueError, match="lifecycle_hooks_disabled"):
        refuse_lifecycle_when_disabled(0)
    refuse_lifecycle_when_disabled(1)
    assert wheel_manager._logger.name == "protocore.hooks.manager"


async def test_a_dispatch_is_not_a_turn_of_the_runtime(mw) -> None:
    from protocore import _rs

    manager = HookManager()
    manager.register(HookEvent.pre_tool_use, mw.RegistrationKind.decide, lambda _ctx: mw.LifecycleVerdict.allow,
                     owner="d")
    before = _rs.runtime_info()
    outcome = await manager.dispatch(_ctx(mw))
    after = _rs.runtime_info()
    assert outcome.allowed
    assert after["drives_total"] == before["drives_total"]
    assert after["drives_native"] == before["drives_native"]
