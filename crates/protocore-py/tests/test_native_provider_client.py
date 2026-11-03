# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``client=``: the native provider sends through the caller's ``httpx`` client.

As with the Python adapter, the client is the caller's: its transport, mounts,
auth and event hooks apply, a request the client cannot make is the failure the
provider reports, an exception that is not an ``httpx.HTTPError`` reaches the
caller as it is, and the provider never closes it.
"""
from __future__ import annotations

import asyncio
import json
from typing import Any

import pytest

httpx = pytest.importorskip("httpx")
from protocore.contracts.llm import LLMError, LLMTimeoutError, ProviderDeltaKind, ProviderFailureReason  # noqa: E402
from protocore.native.openai import NativeOpenAICompatibleProvider  # noqa: E402
from protocore.providers.openai_compat import EndpointSpec  # noqa: E402

from test_native_provider_server import REQUEST  # noqa: E402

SPEC = EndpointSpec(name="held", base_url="http://llm.invalid/v1", first_byte_timeout_seconds=0.3, first_byte_retries=0)
ANSWER = {"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 3, "completion_tokens": 1}}
STREAM = "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in (
    {"choices": [{"delta": {"content": "he"}}]},
    {"choices": [{"delta": {"content": "llo"}, "finish_reason": "stop"}]},
    {"choices": [], "usage": {"prompt_tokens": 2, "completion_tokens": 2}},
)) + "data: [DONE]\n\n"


def client_of(handler: Any, **kwargs: Any) -> httpx.AsyncClient:
    return httpx.AsyncClient(transport=httpx.MockTransport(handler), **kwargs)


async def test_a_plain_call_goes_through_the_clients_transport() -> None:
    seen: list[httpx.Request] = []

    async def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        return httpx.Response(200, json=ANSWER)

    client = client_of(handler, headers={"x-from-client": "yes"}, event_hooks={"request": [_stamp]})
    provider = NativeOpenAICompatibleProvider(SPEC, client=client)
    assert (await provider.complete_text(REQUEST)).message.text == "ok"
    (request,) = seen
    assert str(request.url) == "http://llm.invalid/v1/chat/completions"
    assert request.headers["x-from-client"] == "yes" and request.headers["x-hook"] == "ran"
    assert json.loads(request.content)["model"] == "m"
    await provider.aclose()
    assert not client.is_closed, "a borrowed client is never closed"


async def _stamp(request: httpx.Request) -> None:
    request.headers["x-hook"] = "ran"


async def test_a_stream_is_read_line_by_line_from_the_clients_response() -> None:
    async def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, content=STREAM.encode(), headers={"content-type": "text/event-stream"})

    provider = NativeOpenAICompatibleProvider(SPEC, client=client_of(handler))
    kinds = [d.kind async for d in provider.stream_with_tools(REQUEST)]
    assert kinds[-1] is ProviderDeltaKind.finish and kinds.count(ProviderDeltaKind.text) == 2


async def test_what_httpx_raises_is_classified_like_the_python_adapter_does() -> None:
    errors: list[Exception] = [httpx.ConnectError("refused"), httpx.ReadTimeout("slow"), httpx.DecodingError("bad gzip")]
    reasons: list[ProviderFailureReason] = []
    for error in errors:
        async def handler(request: httpx.Request, error: Exception = error) -> httpx.Response:
            raise error

        provider = NativeOpenAICompatibleProvider(SPEC, client=client_of(handler))
        with pytest.raises(LLMError) as raised:
            await provider.complete_text(REQUEST)
        reasons.append(raised.value.classified.reason)
        assert str(raised.value).startswith(f"held: {type(error).__name__}: ")
        assert isinstance(raised.value, LLMTimeoutError) is isinstance(error, httpx.TimeoutException)
    assert reasons == [ProviderFailureReason.connection, ProviderFailureReason.timeout, ProviderFailureReason.unknown]


async def test_an_exception_that_is_not_httpx_reaches_the_caller_as_it_is() -> None:
    async def handler(request: httpx.Request) -> httpx.Response:
        raise KeyError("not an http error")

    provider = NativeOpenAICompatibleProvider(SPEC, client=client_of(handler))
    with pytest.raises(KeyError):
        await provider.complete_text(REQUEST)
    with pytest.raises(KeyError):
        [d async for d in provider.stream_with_tools(REQUEST)]


async def test_a_silent_client_is_sent_the_identical_request_again_and_cancelled_each_time() -> None:
    seen: list[bytes] = []
    cancelled: list[bool] = []

    async def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request.content)
        if len(seen) == 1:
            try:
                await asyncio.sleep(30)
            except asyncio.CancelledError:
                cancelled.append(True)
                raise
        return httpx.Response(200, content=STREAM.encode())

    spec = EndpointSpec(name="held", base_url="http://llm.invalid/v1", first_byte_timeout_seconds=0.2, first_byte_retries=1)
    provider = NativeOpenAICompatibleProvider(spec, client=client_of(handler))
    kinds = [d.kind async for d in provider.stream_with_tools(REQUEST)]
    assert cancelled == [True] and len(seen) == 2 and seen[0] == seen[1]
    assert kinds[0] is ProviderDeltaKind.progress and kinds[-1] is ProviderDeltaKind.finish


async def test_the_response_is_closed_when_the_stream_ends_early_and_on_a_refusal() -> None:
    closed: list[str] = []

    class Body(httpx.AsyncByteStream):
        def __init__(self, name: str, data: bytes) -> None:
            self.name, self.data = name, data

        async def __aiter__(self) -> Any:
            yield self.data

        async def aclose(self) -> None:
            closed.append(self.name)

    answers = [
        httpx.Response(200, stream=Body("early", STREAM.encode())),
        httpx.Response(429, stream=Body("refused", b'{"error": {"message": "slow"}}'), headers={"retry-after": "3"}),
    ]

    async def handler(request: httpx.Request) -> httpx.Response:
        return answers.pop(0)

    provider = NativeOpenAICompatibleProvider(SPEC, client=client_of(handler))
    stream = provider.stream_with_tools(REQUEST)
    await stream.__anext__()
    await stream.aclose()
    assert closed == ["early"]
    with pytest.raises(LLMError) as raised:
        [d async for d in provider.stream_with_tools(REQUEST)]
    assert raised.value.classified.reason is ProviderFailureReason.rate_limit and raised.value.classified.retry_after_seconds == 3
    assert closed == ["early", "refused"]


async def test_the_clients_tokenizer_route_is_used_for_counting() -> None:
    seen: list[str] = []

    async def handler(request: httpx.Request) -> httpx.Response:
        seen.append(str(request.url))
        return httpx.Response(200, json={"count": 41})

    spec = EndpointSpec(name="held", base_url="http://llm.invalid/v1", tokenize="vllm")  # type: ignore[arg-type]
    provider = NativeOpenAICompatibleProvider(spec, client=client_of(handler))
    assert await provider.count_request_tokens(REQUEST) == 41
    assert seen == ["http://llm.invalid/tokenize"]
