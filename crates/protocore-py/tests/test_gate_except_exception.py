# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Every ``except Exception`` of the pin that the binding carries over lets ``UnbuiltError`` through.

The pin catches a host failure at nine places and goes on (isolates a handler,
counts a failed probe as a miss, fails a hook closed ...). On the wheel the
same places catch the same failures, with one difference on purpose: an
``UnbuiltError`` says a part is not built, not that the host failed, so
swallowing it would answer what the pin, whose part is built, does not. The
binding decides with ``surface::unbuilt::caught_by_except_exception``; each
test below drives one call site of it twice - with an ordinary ``Exception``
(handled as the pin handles it) and with an ``UnbuiltError`` (comes out) - and
``test_every_call_site_has_a_test`` fails when a tenth appears.
"""
from __future__ import annotations

import asyncio
import logging
import random
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.hooks import HookResult
from protocore.contracts.llm import LLMRequest
from protocore.contracts.resilience import TransportCallSpec
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_registry import ToolVisibilityPolicy
from protocore.contracts.tools import ToolContext
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.events import EventBus, EventName
from protocore.runtime.tool_permission import ToolPermissionGate
from protocore.providers.chain import ChainRung, ListProviderChain
from protocore.providers.context_window import ContextWindowResolver
from protocore.runtime.history_persist import OrderedHistoryPersister
from protocore.runtime.request_budget import ExactTokenCountCache, count_request_tokens_exactly
from protocore.runtime.resilience import ResiliencePolicy, resilient_transport_call

SRC = Path(__file__).resolve().parents[1] / "src"

#: The call sites of ``caught_by_except_exception`` in the binding's source, by file.
SITES = {
    "bind/leaves/events.rs": 1,  # EventBus.publish: a handler raised
    "bind/window/persist.rs": 1,  # OrderedHistoryPersister: a write failed
    "bind/stream/request_budget.rs": 1,  # count_request_tokens_exactly: the provider's count failed
    "bind/stream/resilience.rs": 1,  # `escapes`: the transport, the observer, the rebuild hook
    "bind/dispatch/permission.rs": 1,  # ToolPermissionGate.check: the PreToolUse hook raised
    "bind/providers/chain.rs": 2,  # ListProviderChain.advance: a rung's factory raised (call, await)
    "bind/providers/context_window.rs": 2,  # ContextWindowResolver: the probe raised (call, await)
}

NOT_BUILT = "protocore.somewhere.Part is not built yet: its native translation has not landed in this wheel"


def unbuilt() -> UnbuiltError:
    return UnbuiltError(NOT_BUILT)


def test_every_call_site_has_a_test() -> None:
    found = {}
    for path in sorted(SRC.rglob("*.rs")):
        count = len(re.findall(r"\bcaught_by_except_exception\(", path.read_text(encoding="utf-8")))
        if count and path.name != "unbuilt.rs":
            found[path.relative_to(SRC).as_posix()] = count
    assert found == SITES, "a call site of caught_by_except_exception came or went: add or drop its test below"


def test_the_decision_itself() -> None:
    assert issubclass(UnbuiltError, Exception), "that is why an `except Exception` would take it"


# ---- 1. events.rs: a handler of the bus raised --------------------------------------------


async def _publish(error: BaseException, caplog: pytest.LogCaptureFixture) -> tuple[list[str], BaseException | None]:
    bus = EventBus()
    seen: list[str] = []

    def bad(payload: Any) -> None:
        raise error

    def after(payload: Any) -> None:
        seen.append("after")

    bus.subscribe(EventName.tool_call_start, bad)
    bus.subscribe(EventName.tool_call_start, after)
    caught: BaseException | None = None
    with caplog.at_level(logging.WARNING):
        try:
            await bus.publish(EventName.tool_call_start, {})
        except BaseException as exc:  # noqa: BLE001 - the outcome is asserted
            caught = exc
    return seen, caught


def test_a_handler_that_raises_is_isolated(caplog: pytest.LogCaptureFixture) -> None:
    seen, caught = asyncio.run(_publish(RuntimeError("boom"), caplog))
    assert caught is None and seen == ["after"]
    assert [r.exc_info[0] for r in caplog.records] == [RuntimeError]


def test_a_handler_that_is_not_built_is_not_isolated(caplog: pytest.LogCaptureFixture) -> None:
    seen, caught = asyncio.run(_publish(unbuilt(), caplog))
    assert isinstance(caught, UnbuiltError)
    assert seen == [] and not caplog.records


# ---- 2. persist.rs: a write of the history failed -----------------------------------------


@dataclass
class _Engine:
    history: list[Message]
    session_state_changed: bool = False
    forgotten: int = 0

    def forget_persisted_history(self) -> None:
        self.forgotten += 1


async def _write_that_raises(error: BaseException, caplog: pytest.LogCaptureFixture):
    async def write(delta: Any) -> None:
        raise error

    engine = _Engine([Message(role=MessageRole.user, content_blocks=[TextBlock(text="one")])])
    persister = OrderedHistoryPersister(write)
    persister.persist_session_history(engine)
    tasks = list(persister._tasks)
    with caplog.at_level(logging.WARNING):
        try:
            await persister.flush()
        except Exception as exc:  # noqa: BLE001 - HistoryPersistError says the store is behind
            flushed: BaseException | None = exc
        else:
            flushed = None
    return engine, persister, tasks, flushed


def test_a_lost_write_is_logged_and_the_next_one_repairs(caplog: pytest.LogCaptureFixture) -> None:
    engine, persister, tasks, flushed = asyncio.run(_write_that_raises(RuntimeError("down"), caplog))
    assert type(flushed).__name__ == "HistoryPersistError"
    assert persister.behind is True and engine.forgotten >= 1
    assert any("session history write failed" in r.getMessage() for r in caplog.records)
    assert all(t.exception() is None for t in tasks)


def test_a_write_that_is_not_built_is_not_a_lost_write(caplog: pytest.LogCaptureFixture) -> None:
    engine, persister, tasks, flushed = asyncio.run(_write_that_raises(unbuilt(), caplog))
    # The write's own task ends with the UnbuiltError; the store is not recorded as behind
    # (nobody wrote and failed), the engine is not told to forget, nothing is logged as a lost write.
    assert [type(t.exception()) for t in tasks] == [UnbuiltError]
    assert persister.behind is False and engine.forgotten == 0
    assert not any("session history write failed" in r.getMessage() for r in caplog.records)


# ---- 3. request_budget.rs: the provider's exact count failed ------------------------------


def _request() -> LLMRequest:
    return LLMRequest(
        model="m", messages=[Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])], max_tokens=100)


class _CountsAsync:
    def __init__(self, error: BaseException) -> None:
        self.error = error

    async def count_request_tokens(self, request: Any) -> int:
        raise self.error


class _CountsAtTheCall:
    def __init__(self, error: BaseException) -> None:
        self.error = error

    def count_request_tokens(self, request: Any) -> int:
        raise self.error


@pytest.mark.parametrize("provider", [_CountsAsync, _CountsAtTheCall], ids=["awaited", "at the call"])
def test_a_count_that_fails_backs_off_and_uses_the_estimate(provider: type, caplog: pytest.LogCaptureFixture) -> None:
    cache = ExactTokenCountCache()

    async def go() -> Any:
        return await count_request_tokens_exactly(_request(), provider(RuntimeError("down")), LoopConstants(), cache=cache)

    with caplog.at_level(logging.WARNING):
        assert asyncio.run(go()) is None
    assert cache.backoff_until > 0
    assert any("exact request token count failed" in r.getMessage() for r in caplog.records)


@pytest.mark.parametrize("provider", [_CountsAsync, _CountsAtTheCall], ids=["awaited", "at the call"])
def test_a_count_that_is_not_built_comes_out(provider: type, caplog: pytest.LogCaptureFixture) -> None:
    cache = ExactTokenCountCache()

    async def go() -> Any:
        return await count_request_tokens_exactly(_request(), provider(unbuilt()), LoopConstants(), cache=cache)

    with caplog.at_level(logging.WARNING), pytest.raises(UnbuiltError):
        asyncio.run(go())
    assert cache.backoff_until == 0, "a stand-in is not a provider that failed: no back-off"
    assert not caplog.records


# ---- 4. resilience.rs: the transport, the observer and the rebuild hook -------------------


class _Transport:
    def __init__(self, outcomes: list[Any], rebuild: Any = None) -> None:
        self.outcomes = list(outcomes)
        self.calls = 0
        self.rebuild_error = rebuild
        if rebuild is not None:
            self.rebuild = self._rebuild

    async def invoke(self, spec: Any) -> Any:
        self.calls += 1
        outcome = self.outcomes.pop(0)
        if isinstance(outcome, BaseException):
            raise outcome
        return outcome

    async def _rebuild(self) -> None:
        raise self.rebuild_error


async def _transport_call(transport: _Transport, observer: Any = None) -> tuple[Any, BaseException | None, list[float]]:
    slept: list[float] = []

    async def sleep(seconds: float) -> None:
        slept.append(seconds)

    policy = ResiliencePolicy(rc=LoopConstants(resilience_enabled=True, resilience_backoff_base_seconds=1.0,
                                               resilience_backoff_max_seconds=8.0))
    try:
        value = await resilient_transport_call(
            transport, TransportCallSpec(host_key="h", idempotent=True, timeout_ms=2_000), policy=policy,
            max_attempts=3, on_attempt=observer, sleep=sleep, rng=random.Random(11))
    except BaseException as exc:  # noqa: BLE001 - the outcome is asserted
        return None, exc, slept
    return value, None, slept


def test_a_transport_failure_is_retried_as_the_pin_does() -> None:
    transport = _Transport([ConnectionResetError("reset"), "ok"])
    value, error, slept = asyncio.run(_transport_call(transport))
    assert (value, error, transport.calls) == ("ok", None, 2) and slept


def test_a_transport_that_is_not_built_is_not_retried() -> None:
    transport = _Transport([unbuilt(), "ok"])
    value, error, slept = asyncio.run(_transport_call(transport))
    assert isinstance(error, UnbuiltError) and transport.calls == 1 and slept == []


def test_an_observer_that_raises_is_best_effort_telemetry(caplog: pytest.LogCaptureFixture) -> None:
    def observer(attempt: int, error_class: Any, decision: Any) -> None:
        raise RuntimeError("observer")

    transport = _Transport([ConnectionResetError("reset"), "ok"])
    with caplog.at_level(logging.WARNING):
        value, error, _ = asyncio.run(_transport_call(transport, observer))
    assert (value, error) == ("ok", None) and caplog.records


def test_an_observer_that_is_not_built_comes_out(caplog: pytest.LogCaptureFixture) -> None:
    def observer(attempt: int, error_class: Any, decision: Any) -> None:
        raise unbuilt()

    transport = _Transport([ConnectionResetError("reset"), "ok"])
    with caplog.at_level(logging.WARNING):
        value, error, _ = asyncio.run(_transport_call(transport, observer))
    assert isinstance(error, UnbuiltError) and transport.calls == 1 and not caplog.records


def test_a_rebuild_hook_that_fails_is_logged_and_the_retry_goes_on(caplog: pytest.LogCaptureFixture) -> None:
    transport = _Transport([ConnectionResetError("reset"), "ok"], rebuild=RuntimeError("no"))
    with caplog.at_level(logging.WARNING):
        value, error, _ = asyncio.run(_transport_call(transport))
    assert (value, error, transport.calls) == ("ok", None, 2) and caplog.records


def test_a_rebuild_hook_that_is_not_built_comes_out(caplog: pytest.LogCaptureFixture) -> None:
    transport = _Transport([ConnectionResetError("reset"), "ok"], rebuild=unbuilt())
    with caplog.at_level(logging.WARNING):
        value, error, _ = asyncio.run(_transport_call(transport))
    assert isinstance(error, UnbuiltError) and transport.calls == 1 and not caplog.records


# ---- 5. permission.rs: the PreToolUse hook raised -----------------------------------------


@dataclass
class _Tool:
    name: str
    side_effect_class: Any = None


class _Hooks:
    def __init__(self, error: BaseException) -> None:
        self.error = error
        self.calls = 0

    async def invoke(self, event: Any, payload: Any, tenant_id: Any) -> HookResult:
        self.calls += 1
        raise self.error


async def _check(error: BaseException) -> Any:
    gate = ToolPermissionGate()
    return await gate.check(
        tool=_Tool("Read"), arguments={"path": "/x"}, ctx=ToolContext(run_id="r", tenant_id="t", session_id="s"),
        visibility_policy=ToolVisibilityPolicy(), subagent_whitelist=None, child_run=False,
        hook_manager=_Hooks(error), skip_pre_tool_approval=False)


def test_a_hook_that_raises_fails_the_call_closed(caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING):
        decision = asyncio.run(_check(RuntimeError("hook crashed")))
    assert str(decision.outcome).endswith("deny") or "deny" in str(decision.outcome).lower()
    assert caplog.records


def test_a_hook_that_is_not_built_is_not_a_denial(caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING), pytest.raises(UnbuiltError):
        asyncio.run(_check(unbuilt()))
    assert not caplog.records


# ---- 6. chain.rs: a rung's factory raised, when called and when awaited -------------------


class _Provider:
    pass


def _factory(error: BaseException, *, at_the_call: bool):
    if at_the_call:
        def factory() -> Any:
            raise error
        return factory

    async def factory() -> Any:  # type: ignore[misc]
        raise error

    return factory


async def _advance(error: BaseException, *, at_the_call: bool) -> tuple[Any, ListProviderChain]:
    chain = ListProviderChain([
        ChainRung(name="a", model="a", provider=_Provider()),
        ChainRung(name="b", model="b", factory=_factory(error, at_the_call=at_the_call)),
        ChainRung(name="c", model="c", provider=_Provider()),
    ])
    try:
        return await chain.advance(reason="first"), chain
    except BaseException as exc:  # noqa: BLE001 - the outcome is asserted
        return exc, chain


@pytest.mark.parametrize("at_the_call", [True, False], ids=["at the call", "awaited"])
def test_a_rung_that_cannot_be_built_is_skipped(at_the_call: bool) -> None:
    advanced, chain = asyncio.run(_advance(RuntimeError("no key"), at_the_call=at_the_call))
    assert advanced is True and chain.position == 2
    assert [name for name, _ in chain.attempted()][-1] == "b"


@pytest.mark.parametrize("at_the_call", [True, False], ids=["at the call", "awaited"])
def test_a_rung_that_is_not_built_is_not_skipped(at_the_call: bool) -> None:
    advanced, chain = asyncio.run(_advance(unbuilt(), at_the_call=at_the_call))
    assert isinstance(advanced, UnbuiltError)
    assert chain.position == 0, "the cursor did not move past a rung nobody could build"
    # The lock was given back: the next advance is not stuck behind a dead one.
    again, _ = asyncio.run(_advance(RuntimeError("no key"), at_the_call=at_the_call))
    assert again is True


# ---- 7. context_window.rs: the probe raised, when called and when awaited -----------------


def _probe(error: BaseException, *, at_the_call: bool):
    if at_the_call:
        def probe(model: str) -> Any:
            raise error
        return probe

    async def probe(model: str) -> Any:  # type: ignore[misc]
        raise error

    return probe


async def _resolve(error: BaseException, *, at_the_call: bool) -> Any:
    resolver = ContextWindowResolver(probe=_probe(error, at_the_call=at_the_call))
    try:
        return await resolver.resolve("model-x")
    except BaseException as exc:  # noqa: BLE001 - the outcome is asserted
        return exc


@pytest.mark.parametrize("at_the_call", [True, False], ids=["at the call", "awaited"])
def test_a_probe_that_fails_is_a_miss(at_the_call: bool, caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING):
        assert asyncio.run(_resolve(RuntimeError("down"), at_the_call=at_the_call)) is None
    assert any("asking for the context window of model-x failed" in r.getMessage() for r in caplog.records)


@pytest.mark.parametrize("at_the_call", [True, False], ids=["at the call", "awaited"])
def test_a_probe_that_is_not_built_is_not_a_miss(at_the_call: bool, caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING):
        got = asyncio.run(_resolve(unbuilt(), at_the_call=at_the_call))
    assert isinstance(got, UnbuiltError)
    assert not caplog.records


def test_a_probe_that_is_not_built_does_not_leave_the_lock_held() -> None:
    async def twice() -> tuple[Any, Any]:
        resolver = ContextWindowResolver(probe=_probe(unbuilt(), at_the_call=False))
        first = None
        try:
            await resolver.resolve("model-x")
        except UnbuiltError as exc:
            first = exc
        # A second ask gets as far as the probe again instead of waiting on a lock nobody releases.
        try:
            await asyncio.wait_for(resolver.resolve("model-x"), 2)
        except UnbuiltError as exc:
            return first, exc
        return first, None

    first, second = asyncio.run(twice())
    assert isinstance(first, UnbuiltError) and isinstance(second, UnbuiltError)
