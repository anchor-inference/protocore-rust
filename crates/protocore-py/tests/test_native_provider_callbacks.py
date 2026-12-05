# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The Python callbacks of the native provider, as the Python adapter runs them.

``image_loader``, ``on_usage``, ``on_failure``, ``admission`` and ``pricing``
are awaited in the task that awaits the provider, on the loop's thread, in
that task's context. A reservation is settled once or released once, on every
way out of a call: an answer, a refusal, an error in the middle of a stream, a
cancellation anywhere, a stream abandoned by its reader. What a callback
raises is the reference's business: an ``Exception`` of an observer or of the
ledger is logged and the call goes on, a ``SpendRefused`` is a budget failure,
a cancellation always passes through.
"""
from __future__ import annotations

import asyncio
import contextvars
import gc
import json
import logging
import threading
from typing import Any

import pytest

pytest.importorskip("httpx")
from protocore._rs import runtime_info  # noqa: E402
from protocore.contracts.llm import (  # noqa: E402
    LLMError,
    LLMProviderError,
    LLMRequest,
    ProviderDeltaKind,
    ProviderFailureReason,
)
from protocore.native.openai import NativeOpenAICompatibleProvider  # noqa: E402
from protocore.providers.openai_compat.provider import FailureObservation, UsageObservation  # noqa: E402
from protocore.providers.spend import ModelPricing, SpendEnd, SpendEstimate, SpendRefused, SpendSettlement  # noqa: E402

from test_native_provider_server import REQUEST, make  # noqa: E402

ANSWER = ("json", 200, json.dumps({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 10, "completion_tokens": 2}}))
STREAM = ("sse", [
    json.dumps({"choices": [{"delta": {"content": "he"}, "finish_reason": None}]}),
    json.dumps({"choices": [{"delta": {"content": "llo"}, "finish_reason": "stop"}]}),
    json.dumps({"choices": [], "usage": {"prompt_tokens": 7, "completion_tokens": 3}}),
])
HANG = ("sse-hang", [json.dumps({"choices": [{"delta": {"content": "begin"}, "finish_reason": None}]})])
CUT = ("sse-abort", [json.dumps({"choices": [{"delta": {"content": "begin"}, "finish_reason": None}]})])
REFUSED = ("json", 429, '{"error": {"message": "slow down"}}', {"Retry-After": "7", "Set-Cookie": "secret"})


class Ledger:
    """An ``ISpendAdmission`` that writes down what it is asked, with the thread and task."""

    def __init__(self, *, reserve: Any = "res-1") -> None:
        self.log: list[tuple[Any, ...]] = []
        self.reserve_answer = reserve
        self.settle_raises: BaseException | None = None
        self.release_raises: BaseException | None = None
        self.where: list[tuple[str, int, asyncio.Task[Any] | None]] = []
        self.blocks: asyncio.Event | None = None

    def _at(self, name: str) -> None:
        self.where.append((name, threading.get_ident(), asyncio.current_task()))

    async def reserve(self, estimate: SpendEstimate) -> str | None:
        self._at("reserve")
        self.log.append(("reserve", estimate))
        if isinstance(self.reserve_answer, BaseException):
            raise self.reserve_answer
        if self.blocks is not None:
            await self.blocks.wait()
        return self.reserve_answer

    async def settle(self, reservation: str, settlement: SpendSettlement) -> None:
        self._at("settle")
        self.log.append(("settle", reservation, settlement))
        if self.settle_raises is not None:
            raise self.settle_raises

    async def release(self, reservation: str, *, outcome: SpendEnd, detail: str) -> None:
        self._at("release")
        self.log.append(("release", reservation, outcome, detail))
        if self.release_raises is not None:
            raise self.release_raises

    def names(self) -> list[str]:
        return [entry[0] for entry in self.log]


async def settled(ledger: Ledger, count: int) -> None:
    for _ in range(200):
        if len(ledger.log) >= count:
            return
        await asyncio.sleep(0.01)


# reserve, settle, release -----------------------------------------------------


async def test_a_plain_call_reserves_then_settles_with_the_usage() -> None:
    server = await make([ANSWER])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    response = await provider.complete_text(REQUEST)
    assert response.message.text == "ok"
    assert ledger.names() == ["reserve", "settle"]
    estimate, settlement = ledger.log[0][1], ledger.log[1][2]
    assert isinstance(estimate, SpendEstimate)
    assert (estimate.endpoint, estimate.model, estimate.purpose, estimate.max_output_tokens) == ("fake", "m", "text", 4096)
    assert estimate.prompt_tokens > 0 and estimate.cost_usd is None
    assert isinstance(settlement, SpendSettlement)
    assert settlement.usage["input_tokens"] == 10 and settlement.raw == {"prompt_tokens": 10, "completion_tokens": 2}
    assert settlement.complete is True and settlement.cost_usd is None
    assert ledger.log[1][1] == "res-1"


async def test_a_streamed_call_settles_before_the_usage_delta_and_never_releases() -> None:
    server = await make([STREAM])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    seen: list[tuple[ProviderDeltaKind, list[str]]] = []
    async for delta in provider.stream_with_tools(REQUEST):
        seen.append((delta.kind, ledger.names()))
    usage_at = [names for kind, names in seen if kind is ProviderDeltaKind.usage]
    assert usage_at == [["reserve", "settle"]]
    assert ledger.names() == ["reserve", "settle"]


async def test_the_callbacks_run_on_the_loop_in_the_task_that_awaits_the_provider() -> None:
    server = await make([ANSWER])
    ledger = Ledger()
    usage_at: list[tuple[int, asyncio.Task[Any] | None, str | None]] = []
    var: contextvars.ContextVar[str] = contextvars.ContextVar("var")

    async def on_usage(observation: UsageObservation) -> None:
        usage_at.append((threading.get_ident(), asyncio.current_task(), var.get(None)))

    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger, on_usage=on_usage)
    var.set("mine")
    before = runtime_info().get("py_enter_on_workers")
    task = asyncio.current_task()
    await provider.complete_text(REQUEST)
    assert [w[1] for w in ledger.where] == [threading.get_ident()] * 2
    assert all(w[2] is task for w in ledger.where)
    assert usage_at == [(threading.get_ident(), task, "mine")]
    assert runtime_info().get("py_enter_on_workers") == before, "a worker took the GIL"


async def test_a_refusal_releases_as_refused_after_the_failure_observer() -> None:
    server = await make([REFUSED])
    ledger = Ledger()
    heard: list[FailureObservation] = []

    async def on_failure(observation: FailureObservation) -> None:
        heard.append(observation)
        ledger.log.append(("failure", observation.status))

    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger, on_failure=on_failure)
    with pytest.raises(LLMError):
        await provider.complete_text(REQUEST)
    assert ledger.names() == ["reserve", "failure", "release"]
    assert ledger.log[2][2:] == (SpendEnd.refused, "the server refused the request")
    (observation,) = heard
    assert (observation.endpoint, observation.model, observation.status) == ("fake", "m", 429)
    assert "slow down" in observation.body
    assert dict(observation.headers) == {"retry-after": "7"}
    assert observation.failure is not None and observation.failure.reason is ProviderFailureReason.rate_limit
    assert observation.error.classified is not None


async def test_an_error_in_the_middle_of_a_stream_releases_as_interrupted_once() -> None:
    server = await make([CUT])
    # The cut waits for the first delta: Windows throws away what a socket received and nobody read yet when the
    # peer resets it, so a reset sent at once can reach the client before the event it follows.
    server.cut = asyncio.Event()
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    stream = provider.stream_with_tools(REQUEST)
    kinds = []
    with pytest.raises(LLMProviderError) as failed:
        async for delta in stream:
            kinds.append(delta.kind)
            server.cut.set()
    assert kinds == [ProviderDeltaKind.text]
    assert failed.value.classified.reason is ProviderFailureReason.connection
    await stream.aclose()
    assert ledger.names() == ["reserve", "release"]
    assert ledger.log[1][2:] == (SpendEnd.interrupted, "the request ended without a usage report")


async def test_a_cancelled_stream_awaits_its_release_before_the_cancellation_goes_on() -> None:
    server = await make([HANG])
    ledger = Ledger()
    release_ran = asyncio.Event()
    original = ledger.release

    async def release(reservation: str, *, outcome: SpendEnd, detail: str) -> None:
        await asyncio.sleep(0.05)  # the release awaits: the cancellation must wait for it
        await original(reservation, outcome=outcome, detail=detail)
        release_ran.set()

    ledger.release = release  # type: ignore[method-assign]
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    got = asyncio.Event()

    async def consume() -> None:
        async for _ in provider.stream_with_tools(REQUEST):
            got.set()

    task = asyncio.create_task(consume())
    await asyncio.wait_for(got.wait(), 5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert release_ran.is_set(), "the cancellation outran the release"
    assert ledger.names() == ["reserve", "release"]
    assert ledger.log[1][2] is SpendEnd.interrupted
    for _ in range(100):
        if server.open == 0:
            break
        await asyncio.sleep(0.02)
    assert server.open == 0


async def test_a_cancelled_plain_call_releases_once_as_interrupted() -> None:
    server = await make([("silent",)])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    task = asyncio.create_task(provider.complete_text(REQUEST))
    await settled(ledger, 1)
    await asyncio.sleep(0.1)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert ledger.names() == ["reserve", "release"]
    assert ledger.log[1][2] is SpendEnd.interrupted


async def test_a_cancellation_inside_reserve_is_thrown_into_it_and_nothing_is_released() -> None:
    server = await make([ANSWER])
    ledger = Ledger()
    ledger.blocks = asyncio.Event()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    task = asyncio.create_task(provider.complete_text(REQUEST))
    await settled(ledger, 1)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert ledger.names() == ["reserve"]
    assert not server.seen


async def test_a_cancellation_inside_a_callback_reaches_it_and_the_release_still_runs() -> None:
    server = await make([ANSWER])
    ledger = Ledger()
    inside = asyncio.Event()
    cancelled: list[bool] = []

    async def on_usage(observation: UsageObservation) -> None:
        inside.set()
        try:
            await asyncio.sleep(30)
        except asyncio.CancelledError:
            cancelled.append(True)
            raise

    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger, on_usage=on_usage)
    task = asyncio.create_task(provider.complete_text(REQUEST))
    await asyncio.wait_for(inside.wait(), 5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert cancelled == [True]
    assert ledger.names() == ["reserve", "release"]


async def test_a_refused_reservation_is_a_budget_failure_and_nothing_is_sent() -> None:
    server = await make([ANSWER])
    ledger = Ledger(reserve=SpendRefused("daily cap", retry_after_seconds=30))
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    with pytest.raises(LLMProviderError) as failed:
        await provider.complete_text(REQUEST)
    assert str(failed.value) == "fake: refused by the spend budget: daily cap"
    classified = failed.value.classified
    assert (classified.reason, classified.retryable, classified.retry_after_seconds) == (ProviderFailureReason.budget, False, 30.0)
    assert not server.seen and ledger.names() == ["reserve"]
    with pytest.raises(LLMProviderError):
        async for _ in provider.stream_with_tools(REQUEST):
            pass
    assert not server.seen


async def test_a_reserve_that_raises_propagates_as_it_is() -> None:
    server = await make([ANSWER])
    ledger = Ledger(reserve=RuntimeError("ledger down"))
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    with pytest.raises(RuntimeError, match="ledger down"):
        await provider.complete_text(REQUEST)
    assert not server.seen


async def test_a_reserve_that_returns_none_needs_no_accounting() -> None:
    server = await make([ANSWER])
    ledger = Ledger(reserve=None)
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    await provider.complete_text(REQUEST)
    assert ledger.names() == ["reserve"]


async def test_a_ledger_that_cannot_settle_or_release_does_not_change_the_outcome(caplog: pytest.LogCaptureFixture) -> None:
    server = await make([ANSWER, ("json", 500, "{}")])
    ledger = Ledger()
    ledger.settle_raises = RuntimeError("booked nothing")
    ledger.release_raises = RuntimeError("lost it")
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    with caplog.at_level(logging.ERROR):
        assert (await provider.complete_text(REQUEST)).message.text == "ok"
        with pytest.raises(LLMError):
            await provider.complete_text(REQUEST)
    assert ledger.names() == ["reserve", "settle", "reserve", "release"]
    messages = [r.getMessage() for r in caplog.records]
    assert any("failed to settle res-1" in m for m in messages)
    assert any("failed to release res-1" in m for m in messages)


async def test_a_cancelled_settle_cancels_the_call_and_nothing_is_released() -> None:
    server = await make([ANSWER])
    ledger = Ledger()
    ledger.settle_raises = asyncio.CancelledError()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    with pytest.raises(asyncio.CancelledError):
        await provider.complete_text(REQUEST)
    assert ledger.names() == ["reserve", "settle"]


async def test_a_stream_abandoned_by_its_reader_releases_when_it_is_closed() -> None:
    server = await make([HANG])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    stream = provider.stream_with_tools(REQUEST)
    await stream.__anext__()
    await stream.aclose()
    assert ledger.names() == ["reserve", "release"]
    await stream.aclose()
    assert ledger.names() == ["reserve", "release"]


# observers --------------------------------------------------------------------


async def test_on_usage_hears_every_report_and_an_exception_of_it_is_logged(caplog: pytest.LogCaptureFixture) -> None:
    server = await make([ANSWER, STREAM])
    heard: list[UsageObservation] = []

    async def on_usage(observation: UsageObservation) -> None:
        heard.append(observation)
        raise RuntimeError("ledger offline")

    provider = NativeOpenAICompatibleProvider(server.spec(), on_usage=on_usage)
    with caplog.at_level(logging.ERROR):
        assert (await provider.complete_text(REQUEST)).message.text == "ok"
        assert [d.kind async for d in provider.stream_with_tools(REQUEST)][-1] is ProviderDeltaKind.finish
    assert [(o.purpose, dict(o.normalized)["input_tokens"], dict(o.raw)["prompt_tokens"]) for o in heard] == [("text", 10, 10), ("stream", 7, 7)]
    assert all(o.endpoint == "fake" and o.model == "m" and o.duration_seconds >= 0 for o in heard)
    assert sum("the usage observer raised" in r.getMessage() for r in caplog.records) == 2


async def test_on_failure_hears_a_refusal_and_an_exception_of_it_is_logged(caplog: pytest.LogCaptureFixture) -> None:
    server = await make([("json", 400, '{"error": {"message": "bad"}}'), STREAM])
    heard: list[FailureObservation] = []

    async def on_failure(observation: FailureObservation) -> None:
        heard.append(observation)
        raise RuntimeError("sink offline")

    provider = NativeOpenAICompatibleProvider(server.spec(), on_failure=on_failure)
    with caplog.at_level(logging.ERROR):
        with pytest.raises(LLMError) as failed:
            await provider.complete_text(REQUEST)
    assert failed.value.classified.reason is ProviderFailureReason.format_error
    assert heard[0].status == 400
    assert any("the failure observer raised" in r.getMessage() for r in caplog.records)


async def test_an_observer_that_is_cancelled_cancels_the_call() -> None:
    server = await make([ANSWER])

    async def on_usage(observation: UsageObservation) -> None:
        raise asyncio.CancelledError

    provider = NativeOpenAICompatibleProvider(server.spec(), on_usage=on_usage)
    with pytest.raises(asyncio.CancelledError):
        await provider.complete_text(REQUEST)


async def test_a_callback_that_returns_a_plain_value_fails_as_await_does() -> None:
    server = await make([ANSWER])
    provider = NativeOpenAICompatibleProvider(server.spec(), on_usage=lambda observation: None)
    # An `Exception` of an observer is logged, so the answer stands.
    assert (await provider.complete_text(REQUEST)).message.text == "ok"
    ledger = Ledger()
    ledger.reserve = lambda estimate: None  # type: ignore[method-assign]
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    with pytest.raises(TypeError) as caught:
        await provider.complete_text(REQUEST)
    assert str(caught.value) == await _await_error(None)


async def _await_error(value: Any) -> str:
    """The text of the `TypeError` this interpreter raises for `await value`."""
    try:
        await value
    except TypeError as error:
        return str(error)
    raise AssertionError(f"{value!r} is awaitable")


# pricing ----------------------------------------------------------------------


async def test_the_price_table_prices_the_estimate_and_the_usage() -> None:
    server = await make([ANSWER])
    ledger = Ledger()
    asked: list[str] = []

    def pricing(model: str) -> ModelPricing:
        asked.append(model)
        return ModelPricing(input=1_000_000.0, output=2_000_000.0)

    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger, pricing=pricing)
    response = await provider.complete_text(REQUEST)
    assert asked == ["m", "m"]
    estimate = ledger.log[0][1]
    assert estimate.cost_usd == estimate.prompt_tokens * 1.0 + 4096 * 2.0
    assert ledger.log[1][2].cost_usd == 14.0 and ledger.log[1][2].usage["cost_usd"] == 14.0
    assert response.usage.response_cost_usd == 14.0


async def test_a_priced_object_of_the_host_is_asked_for_estimate_and_cost() -> None:
    server = await make([ANSWER])
    ledger = Ledger()
    calls: list[tuple[Any, ...]] = []

    class Price:
        def estimate(self, *, prompt_tokens: int, max_output_tokens: int) -> float:
            calls.append(("estimate", prompt_tokens > 0, max_output_tokens))
            return 5.0

        def cost(self, usage: dict[str, Any]) -> float:
            calls.append(("cost", usage["input_tokens"], usage["output_tokens"]))
            return 0.25

    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger, pricing=lambda model: Price())
    response = await provider.complete_text(REQUEST)
    assert calls == [("estimate", True, 4096), ("cost", 10, 2)]
    assert ledger.log[0][1].cost_usd == 5.0 and response.usage.response_cost_usd == 0.25


async def test_no_price_means_no_cost_and_a_server_reported_cost_is_kept() -> None:
    server = await make([ANSWER, ("json", 200, json.dumps({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 1, "completion_tokens": 1, "cost": 0.5}}))])
    asked: list[str] = []

    def pricing(model: str) -> None:
        asked.append(model)

    provider = NativeOpenAICompatibleProvider(server.spec(), pricing=pricing)
    assert (await provider.complete_text(REQUEST)).usage.response_cost_usd is None
    assert (await provider.complete_text(REQUEST)).usage.response_cost_usd == 0.5
    assert asked == ["m"]


async def test_a_price_lookup_that_raises_propagates() -> None:
    server = await make([ANSWER])
    ledger = Ledger()

    def pricing(model: str) -> None:
        raise KeyError(model)

    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger, pricing=pricing)
    with pytest.raises(KeyError):
        await provider.complete_text(REQUEST)
    assert not server.seen and not ledger.log


# image loader and capabilities ------------------------------------------------


def image_request() -> LLMRequest:
    return LLMRequest.model_validate({"model": "m", "messages": [
        {"role": "user", "content_blocks": [{"kind": "text", "text": "look"}]},
        {"role": "user", "content_blocks": [{"kind": "image_ref", "blob_ref": "blob-1", "mime_type": "image/png"}]},
    ]})


async def test_the_image_loader_is_awaited_and_its_bytes_are_sent() -> None:
    from protocore.providers.openai_compat import ImageLimits

    server = await make([ANSWER])
    asked: list[str] = []

    async def loader(blob_ref: str) -> tuple[bytes, str]:
        asked.append(blob_ref)
        return b"PNG", "image/png"

    provider = NativeOpenAICompatibleProvider(server.spec(capabilities=_images()), image_loader=loader)
    await provider.complete_text(image_request())
    assert asked == ["blob-1"]
    content = server.seen[0]["messages"][1]["content"]
    assert content == [{"type": "image_url", "image_url": {"url": "data:image/png;base64,UE5H"}}]
    assert provider.vision_support().images is True
    assert NativeOpenAICompatibleProvider(server.spec(capabilities=_images())).vision_support().images is False
    assert ImageLimits  # the class the capabilities use


def _images() -> Any:
    from protocore.providers.openai_compat import ImageLimits, ProviderCapabilities

    return ProviderCapabilities(images=ImageLimits(max_images=4))


async def test_an_image_loader_that_raises_turns_the_image_into_a_note(caplog: pytest.LogCaptureFixture) -> None:
    server = await make([ANSWER])

    async def loader(blob_ref: str) -> tuple[bytes, str]:
        raise KeyError(blob_ref)

    provider = NativeOpenAICompatibleProvider(server.spec(capabilities=_images()), image_loader=loader)
    with caplog.at_level(logging.WARNING):
        await provider.complete_text(image_request())
    assert server.seen[0]["messages"][1]["content"] == "[image not sent, it could not be loaded: blob-1]"
    assert any("image blob-1 could not be loaded" in r.getMessage() for r in caplog.records)


async def test_an_image_loader_that_is_cancelled_cancels_the_call() -> None:
    server = await make([ANSWER])
    inside = asyncio.Event()

    async def loader(blob_ref: str) -> tuple[bytes, str]:
        inside.set()
        await asyncio.sleep(30)
        return b"", ""

    provider = NativeOpenAICompatibleProvider(server.spec(capabilities=_images()), image_loader=loader)
    task = asyncio.create_task(provider.complete_text(image_request()))
    await asyncio.wait_for(inside.wait(), 5)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert not server.seen


# a stream dropped without aclose -----------------------------------------------


async def quiet(ledger: Ledger, count: int) -> None:
    """The ledger has ``count`` entries, and no more come."""
    await settled(ledger, count)
    await asyncio.sleep(0.2)
    assert len(ledger.log) == count, ledger.names()


async def test_a_stream_dropped_without_aclose_releases_once_in_a_task_of_the_loop() -> None:
    server = await make([HANG])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    stream = provider.stream_with_tools(REQUEST)
    await stream.__anext__()
    assert ledger.names() == ["reserve"]
    del stream
    gc.collect()
    await quiet(ledger, 2)
    assert ledger.names() == ["reserve", "release"]
    assert ledger.log[1][1:] == ("res-1", SpendEnd.interrupted, "the request ended without a usage report")
    name, thread, task = ledger.where[-1]
    assert (name, thread) == ("release", threading.get_ident())
    assert task is not None and task is not asyncio.current_task()
    for _ in range(100):
        if server.open == 0:
            break
        await asyncio.sleep(0.02)
    assert server.open == 0


async def test_a_stream_left_by_break_is_released_when_it_is_collected() -> None:
    server = await make([HANG])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)

    async def first_item() -> None:
        async for _ in provider.stream_with_tools(REQUEST):
            break

    await first_item()
    gc.collect()
    await quiet(ledger, 2)
    assert ledger.names() == ["reserve", "release"]


async def test_a_closed_stream_is_not_released_again_when_it_is_dropped() -> None:
    server = await make([HANG])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    stream = provider.stream_with_tools(REQUEST)
    await stream.__anext__()
    await stream.aclose()
    del stream
    gc.collect()
    await quiet(ledger, 2)
    assert ledger.names() == ["reserve", "release"]


async def test_a_finished_or_untouched_stream_releases_nothing_when_it_is_dropped() -> None:
    server = await make([STREAM])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    untouched = provider.stream_with_tools(REQUEST)
    del untouched
    finished = provider.stream_with_tools(REQUEST)
    async for _ in finished:
        pass
    del finished
    gc.collect()
    await quiet(ledger, 2)
    assert ledger.names() == ["reserve", "settle"]


async def test_a_release_of_a_dropped_stream_that_fails_is_logged_and_nothing_else(caplog: pytest.LogCaptureFixture) -> None:
    server = await make([HANG])
    ledger = Ledger()
    ledger.release_raises = RuntimeError("lost it")
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    stream = provider.stream_with_tools(REQUEST)
    await stream.__anext__()
    with caplog.at_level(logging.ERROR):
        del stream
        gc.collect()
        await quiet(ledger, 2)
        await asyncio.sleep(0.1)
    assert ledger.names() == ["reserve", "release"]
    assert any("failed to release res-1" in r.getMessage() for r in caplog.records)


async def test_a_stream_dropped_from_a_worker_thread_releases_on_the_loop() -> None:
    server = await make([HANG])
    ledger = Ledger()
    provider = NativeOpenAICompatibleProvider(server.spec(), admission=ledger)
    stream = provider.stream_with_tools(REQUEST)
    await stream.__anext__()
    holder = [stream]
    del stream
    await asyncio.to_thread(holder.clear)
    await asyncio.to_thread(gc.collect)
    await quiet(ledger, 2)
    assert ledger.names() == ["reserve", "release"]
    assert ledger.where[-1][1] == threading.get_ident()
