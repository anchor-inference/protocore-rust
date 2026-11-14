# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native provider reuses a kept-alive connection, and the fake server lets it.

Every other test of the provider sends one request per connection; a model
server keeps connections alive and the provider's pool takes them out again.
These pin that the shared fake server serves the next request on the first
connection, so the tests that build on it go through the pool.

The stream comes last. A whole answer is read before the client hands its
response over, so its connection is back in the pool before the next request
is made. A stream's connection goes back from a task of the runtime once the
body has ended, and a request made before that task ran opens a new
connection instead (``hyper``'s pool): how a streamed answer gives its
connection back is pinned without that race in
``crates/protocore-openai/tests/keepalive.rs``, whose client holds every
connect after the first.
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
REPLIES = [("json", 200, ANSWER), ("json", 200, ANSWER), ("json", 200, ANSWER), STREAM]


async def _answers_then_a_stream(provider: NativeOpenAICompatibleProvider) -> None:
    for _ in range(3):
        response = await provider.complete_text(REQUEST)
        assert response.message.content_blocks[0].text == "hi"
    assert [delta async for delta in provider.stream_with_tools(REQUEST)]


async def test_requests_one_after_another_share_one_connection() -> None:
    server = await make(REPLIES)
    await _answers_then_a_stream(NativeOpenAICompatibleProvider(server.spec()))
    assert len(server.seen) == 4
    assert server.connections == 1


async def test_a_server_that_closes_each_connection_gets_one_per_request() -> None:
    server = await make(REPLIES, keep_alive=False)
    await _answers_then_a_stream(NativeOpenAICompatibleProvider(server.spec()))
    assert server.connections == 4
