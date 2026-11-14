# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native provider reuses a kept-alive connection, and the fake server lets it.

Every other test of the provider sends one request per connection; a model
server keeps connections alive and the provider's pool takes them out again.
These pin that the shared fake server serves the second request on the first
connection, so the tests that build on it go through the pool.
"""
from __future__ import annotations

import json

import pytest

pytest.importorskip("httpx")
from protocore.native.openai import NativeOpenAICompatibleProvider  # noqa: E402

from test_native_provider_server import REQUEST, make  # noqa: E402

ANSWER = json.dumps({
    "id": "c", "object": "chat.completion", "model": "m",
    "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
    "usage": {"prompt_tokens": 3, "completion_tokens": 1},
})
STREAM = ("sse", [
    json.dumps({"choices": [{"delta": {"content": "hi"}, "finish_reason": "stop"}]}),
    json.dumps({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 1}}),
])


async def _two_of_each(provider: NativeOpenAICompatibleProvider) -> None:
    for _ in range(2):
        response = await provider.complete_text(REQUEST)
        assert response.message.content_blocks[0].text == "hi"
    for _ in range(2):
        assert [delta async for delta in provider.stream_with_tools(REQUEST)]


async def test_requests_one_after_another_share_one_connection() -> None:
    server = await make([("json", 200, ANSWER), ("json", 200, ANSWER), STREAM])
    await _two_of_each(NativeOpenAICompatibleProvider(server.spec()))
    assert len(server.seen) == 4
    assert server.connections == 1


async def test_a_server_that_closes_each_connection_gets_one_per_request() -> None:
    server = await make([("json", 200, ANSWER), ("json", 200, ANSWER), STREAM], keep_alive=False)
    await _two_of_each(NativeOpenAICompatibleProvider(server.spec()))
    assert server.connections == 4
