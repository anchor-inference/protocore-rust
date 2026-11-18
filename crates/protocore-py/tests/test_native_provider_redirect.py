# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native provider does not follow a redirect, as ``httpx.AsyncClient()`` does not.

A chat-completions request carries the whole history. An endpoint that
answers it with a 3xx pointing elsewhere must not get that body sent to the
other address: the 3xx is the reply, and it fails as the reference's
provider fails on it (the reply is not JSON).
"""
from __future__ import annotations

import pytest

pytest.importorskip("httpx")
from protocore.native.openai import NativeOpenAICompatibleProvider  # noqa: E402
from protocore.providers.openai_compat import OpenAICompatibleProvider  # noqa: E402

from test_native_provider_server import REQUEST, make  # noqa: E402

OK = '{"choices": [{"message": {"content": "redirected"}, "finish_reason": "stop"}]}'


async def _outcome(provider_class: type, status: int, *, stream: bool) -> tuple[int, int, str]:
    target = await make([("json", 200, OK)])
    origin = await make(
        [("json", status, "", {"location": f"http://127.0.0.1:{target.port}/v1/chat/completions"})]
    )
    provider = provider_class(origin.spec())
    try:
        if stream:
            async for _ in provider.stream_with_tools(REQUEST):
                pass
        else:
            await provider.complete_text(REQUEST)
        outcome = "answered"
    except Exception as exc:  # noqa: BLE001 - the outcome is compared
        outcome = f"{type(exc).__name__}: {exc}"
    finally:
        await provider.aclose()
        origin.server.close()
        target.server.close()
    # Connections, not parsed requests: a redirect followed as a GET has no
    # body the fake server would count.
    return len(origin.seen), target.connections, outcome


@pytest.mark.parametrize("status", [301, 302, 303, 307, 308])
async def test_a_redirect_is_not_followed(status: int) -> None:
    origin, target, outcome = await _outcome(NativeOpenAICompatibleProvider, status, stream=False)
    assert (origin, target) == (1, 0), outcome
    assert outcome != "answered"


@pytest.mark.parametrize("stream", [False, True])
async def test_a_redirect_fails_as_the_reference_provider_fails(stream: bool) -> None:
    native = await _outcome(NativeOpenAICompatibleProvider, 307, stream=stream)
    reference = await _outcome(OpenAICompatibleProvider, 307, stream=stream)
    assert native == reference
    assert native[:2] == (1, 0)
