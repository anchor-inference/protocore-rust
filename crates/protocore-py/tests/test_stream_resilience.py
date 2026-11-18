# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The stream area's resilience and delta bridge on the wheel, against the pin's own.

The pin's ``runtime/resilience.py`` and ``runtime/llm/delta_bridge.py`` are
loaded straight from the pinned checkout under a private name (they import
only the contracts, which the wheel serves) and driven through the same
scenarios as the extension's modules: the same calls, sleeps, budget
tokens, exceptions (class, message, ``__cause__``, ``__context__``), log
records and seeded draws.
``PROTOCORE_PINNED_TREE`` names the checkout (the gate sets it); without it
the checkout of ``export/UPSTREAM``'s commit under ``export/pinned/`` is used.
"""
from __future__ import annotations

import asyncio
import importlib.util
import logging
import os
import random
import sys
from pathlib import Path
from typing import Any

import pytest

import protocore.runtime.llm.delta_bridge as native_bridge
import protocore.runtime.resilience as native
from protocore.contracts.llm import LLMStreamEvent, ProviderDelta, ProviderDeltaKind
from protocore.contracts.resilience import (
    ResilienceErrorClass,
    ToolTransportError,
    ToolTransportTimeout,
    TransportCallSpec,
)
from protocore.contracts.runtime_constants import LoopConstants


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _load(relative: str) -> Any:
    source = _pinned_tree() / "protocore" / relative
    assert source.is_file(), f"the pin's {relative} is not at {source}; set PROTOCORE_PINNED_TREE"
    name = "_pinned_" + relative.replace("/", "_").removesuffix(".py")
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, source)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


pinned = _load("runtime/resilience.py")
pinned_bridge = _load("runtime/llm/delta_bridge.py")


class _Verdict:
    def __init__(self, reason: Any, retry_after: Any = None) -> None:
        self.reason = reason
        self.retry_after_seconds = retry_after


def _with_verdict(exc: BaseException, verdict: Any) -> BaseException:
    exc.classified = verdict  # type: ignore[attr-defined]
    return exc


def _failures() -> list[BaseException]:
    return [
        ToolTransportTimeout("Connection RESET by peer"),
        ToolTransportError("429 Too Many Requests"),
        ToolTransportError("whatever", retry_after_seconds=float("nan")),
        ToolTransportError("x", retry_after_seconds="12.5"),  # type: ignore[arg-type]
        ToolTransportError("x", retry_after_seconds=True),  # type: ignore[arg-type]
        BrokenPipeError(),
        TimeoutError("deadline"),
        RuntimeError("ΘROTTLED"),
        _with_verdict(RuntimeError("opaque"), _Verdict(None, 3)),
        _with_verdict(RuntimeError("opaque"), _Verdict(42)),
        _with_verdict(RuntimeError("opaque"), _Verdict("rate_limit", "nope")),
        _with_verdict(ConnectionError("x"), _Verdict(ResilienceErrorClass.unknown)),
    ]


@pytest.mark.parametrize("index", range(len(_failures())))
def test_classification_and_hint_match_the_pin(index: int) -> None:
    exc = _failures()[index]
    assert native.classify_transport_error(exc) is pinned.classify_transport_error(exc)
    a = native.transport_retry_after_seconds(exc)
    b = pinned.transport_retry_after_seconds(exc)
    assert (a, type(a)) == (b, type(b)) or (a != a and b != b)


def test_seeded_decisions_match_the_pin() -> None:
    rc = LoopConstants(
        resilience_enabled=True,
        resilience_backoff_base_seconds=0.5,
        resilience_backoff_max_seconds=7.0,
        resilience_deadline_reserve_seconds=3.0,
    )
    for seed in range(40):
        rng_a, rng_b = random.Random(seed), random.Random(seed)
        for cls in ResilienceErrorClass:
            for attempt in (0, 1, 2, 3):
                kwargs = dict(
                    error_class=cls,
                    idempotent=bool(seed % 3),
                    attempt=attempt,
                    max_attempts=3,
                    remaining_seconds=None if seed % 4 == 0 else float(seed),
                    next_call_timeout_seconds=1.0,
                    previous_backoff_seconds=float(seed % 5),
                    server_reset_seconds=None if seed % 2 else float(seed * 100),
                    budget_suppressed=seed % 7 == 0,
                )
                a = native.ResiliencePolicy(rc=rc).decide(rng=rng_a, **kwargs)
                b = pinned.ResiliencePolicy(rc=rc).decide(rng=rng_b, **kwargs)
                assert a == b, (seed, cls, attempt)


class _Script:
    def __init__(self, script: list[Any], *, rebuild: Any = None) -> None:
        self.script = list(script)
        self.calls = 0
        self.rebuilds = 0
        self._rebuild = rebuild
        if rebuild is not None:
            self.rebuild = self._do_rebuild

    async def invoke(self, spec: TransportCallSpec) -> Any:
        self.calls += 1
        outcome = self.script.pop(0)
        if isinstance(outcome, BaseException):
            raise outcome
        return outcome

    async def _do_rebuild(self) -> None:
        self.rebuilds += 1
        if isinstance(self._rebuild, BaseException):
            raise self._rebuild


def _scenarios() -> list[tuple[str, dict[str, Any]]]:
    return [
        ("give_up", dict(script=[ToolTransportTimeout("t1"), ToolTransportTimeout("t2")], max_attempts=2)),
        ("reset_hint", dict(script=[ToolTransportError("rate limit", retry_after_seconds=4.0), "ok"], max_attempts=3)),
        ("rebuild_fails", dict(script=[ConnectionResetError("reset"), "ok"], rebuild=RuntimeError("no"), max_attempts=3)),
        ("rebuild_cancel", dict(script=[ConnectionResetError("reset"), "ok"], rebuild=asyncio.CancelledError(), max_attempts=3)),
        ("abort", dict(script=[ValueError("permission denied")], max_attempts=3)),
        ("overflow", dict(script=[_with_verdict(RuntimeError("big"), _Verdict("context_overflow"))], max_attempts=3)),
        ("budget", dict(script=[ToolTransportTimeout(f"t{i}") for i in range(5)], max_attempts=5, budget=True)),
        ("budget_ok", dict(script=[ToolTransportTimeout("t"), "ok"], max_attempts=3, budget=True)),
        ("observer_raises", dict(script=[ToolTransportTimeout("t"), "ok"], max_attempts=3, observer=True)),
        ("sync_invoke_raises", dict(script=[], max_attempts=2, sync_raise=True)),
    ]


async def _run(module: Any, name: str, case: dict[str, Any]) -> dict[str, Any]:
    transport = _Script(case["script"], rebuild=case.get("rebuild"))
    if case.get("sync_raise"):
        def _invoke(spec: Any) -> Any:
            transport.calls += 1
            raise TimeoutError("sync")
        transport.invoke = _invoke  # type: ignore[method-assign]
    slept: list[float] = []

    async def _sleep(seconds: float) -> None:
        slept.append(seconds)

    budget = None
    if case.get("budget"):
        budget = module.TokenBucketRetryBudget(max_tokens=2.0, token_ratio=0.5, suppress_below_ratio=0.5)
    seen: list[Any] = []

    def _observer(attempt: int, cls: Any, decision: Any) -> None:
        seen.append((attempt, cls, decision.action))
        if case.get("observer"):
            raise RuntimeError("observer")

    policy = module.ResiliencePolicy(
        rc=LoopConstants(
            resilience_enabled=True,
            resilience_backoff_base_seconds=1.0,
            resilience_backoff_max_seconds=8.0,
        )
    )
    out: dict[str, Any] = {}
    try:
        out["value"] = await module.resilient_transport_call(
            transport,
            TransportCallSpec(host_key="h", idempotent=True, timeout_ms=2_000),
            policy=policy,
            max_attempts=case["max_attempts"],
            budget=budget,
            on_attempt=_observer,
            sleep=_sleep,
            rng=random.Random(11),
        )
    except BaseException as exc:  # noqa: BLE001 - the outcome is compared
        out["raised"] = (type(exc), str(exc), getattr(exc, "host_key", None))
        out["cause"] = type(exc.__cause__)
        out["context"] = type(exc.__context__)
        out["suppress"] = exc.__suppress_context__
    out.update(
        calls=transport.calls,
        rebuilds=transport.rebuilds,
        slept=slept,
        seen=seen,
        tokens=budget.snapshot("h").tokens if budget is not None and budget.snapshot("h") else None,
    )
    return out


@pytest.mark.parametrize(("name", "case"), _scenarios(), ids=[n for n, _ in _scenarios()])
def test_transport_loop_matches_the_pin(name: str, case: dict[str, Any], caplog: pytest.LogCaptureFixture) -> None:
    results = []
    for module in (pinned, native):
        caplog.clear()
        with caplog.at_level(logging.WARNING):
            got = asyncio.run(_run(module, name, dict(case, script=list(case["script"]))))
        got["logs"] = [(r.levelname, r.getMessage(), r.exc_info is not None) for r in caplog.records]
        results.append(got)
    assert results[1] == results[0]


def test_budget_methods_wait_on_the_injected_lock() -> None:
    async def scenario(module: Any) -> list[str]:
        lock = asyncio.Lock()
        order: list[str] = []
        budget = module.TokenBucketRetryBudget(
            max_tokens=3.0, token_ratio=0.1, suppress_below_ratio=0.0, lock=lock
        )
        await lock.acquire()

        async def consume(tag: str) -> None:
            order.append(f"{tag}:{await budget.consume_or_suppress('h')}")

        tasks = [asyncio.ensure_future(consume(t)) for t in "ab"]
        await asyncio.sleep(0)
        order.append("released")
        lock.release()
        await asyncio.gather(*tasks)
        order.append(str(budget.snapshot("h").tokens))
        return order

    assert asyncio.run(scenario(native)) == asyncio.run(scenario(pinned))


def test_budget_refuses_a_non_positive_size() -> None:
    for module in (pinned, native):
        with pytest.raises(ValueError, match="max_tokens must be > 0"):
            module.TokenBucketRetryBudget(max_tokens=0, token_ratio=0.1, suppress_below_ratio=0.0)


def _events() -> list[Any]:
    return [
        LLMStreamEvent(name="message_start", payload={}),
        LLMStreamEvent(name="content_block_delta", payload={"text": "a"}),
        LLMStreamEvent(name="content_block_delta", payload={"text": "b", "kind": "thinking"}),
        LLMStreamEvent(name="content_block_stop", payload={}),
        LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": "c", "tool_name": "Read"}),
        LLMStreamEvent(name="tool_use_input_delta", payload={"tool_call_id": "c"}),
        LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": "c", "truncated_by_output_cap": 1}),
        LLMStreamEvent(name="usage", payload={"input_tokens": 3}),
        LLMStreamEvent(name="weird", payload={}),
        LLMStreamEvent(name="message_stop", payload={"stop_reason": "MAX_TOKENS"}),
        LLMStreamEvent(name="message_stop", payload={}),
    ]


def test_delta_stream_and_turn_events_match_the_pin() -> None:
    async def collect(module: Any) -> list[Any]:
        async def upstream() -> Any:
            for e in _events():
                yield e

        deltas = [d async for d in module.stream_events_to_provider_deltas(upstream())]
        events = []
        for i, d in enumerate(deltas):
            for ev in module.delta_to_turn_events(d, run_id="r", turn_id="t", block_idx=i):
                events.append((ev.type, ev.payload))
        return [d.model_dump() for d in deltas] + events

    assert asyncio.run(collect(native_bridge)) == asyncio.run(collect(pinned_bridge))


def test_delta_stream_raises_what_the_model_refuses() -> None:
    async def first(module: Any) -> Any:
        async def upstream() -> Any:
            yield LLMStreamEvent(name="tool_use_stop", payload={"final_input": "not a dict"})

        stream = module.stream_events_to_provider_deltas(upstream())
        with pytest.raises(Exception) as caught:
            await stream.__anext__()
        with pytest.raises(StopAsyncIteration):
            await stream.__anext__()
        return type(caught.value)

    assert asyncio.run(first(native_bridge)) is asyncio.run(first(pinned_bridge))


def test_finish_reason_normalisation_matches_the_pin() -> None:
    for value in ["END_TURN", "tool_call", None, 3, "Filter", "max_output_tokens", "x"]:
        assert native_bridge._normalise_finish_reason(value) == pinned_bridge._normalise_finish_reason(value)
    delta = ProviderDelta(kind=ProviderDeltaKind.tool_use_input, tool_call_id="c")
    a = native_bridge.delta_to_turn_events(delta, run_id="r", turn_id="t", block_idx=0)
    b = pinned_bridge.delta_to_turn_events(delta, run_id="r", turn_id="t", block_idx=0)
    assert [(e.type, e.payload) for e in a] == [(e.type, e.payload) for e in b]


def test_the_two_sides_are_different_code() -> None:
    # The coroutine function the facade binds stands over the native one
    # (it carries the pin's signature); the code under it is the extension's.
    call = native.resilient_transport_call
    assert type(getattr(call, "__protocore_native__", call)) is not type(pinned.resilient_transport_call)
    assert native.TokenBucketRetryBudget is not pinned.TokenBucketRetryBudget
    assert type(native_bridge.delta_to_turn_events) is not type(pinned_bridge.delta_to_turn_events)
