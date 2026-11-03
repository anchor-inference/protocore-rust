# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The three things ``OpenAICompatibleProvider`` does with its ``httpx`` client.

``NativeOpenAICompatibleProvider(client=...)`` sends through a client the
caller owns, as the Python adapter does. The extension cannot call into
``httpx`` without the GIL, so each operation is a coroutine here that the
extension awaits in the task that awaits the provider, on the loop's thread.
What ``httpx`` raises leaves these coroutines as it is; the extension
classifies it (``_transport_error``).
"""
from __future__ import annotations

from typing import Any


class Reply:
    """A response opened with ``send(stream=True)`` and the lines of its body."""

    __slots__ = ("_lines", "_response", "headers", "status")

    def __init__(self, response: Any) -> None:
        self._response = response
        self._lines = response.aiter_lines()
        self.status: int = response.status_code
        self.headers: list[tuple[str, str]] = list(response.headers.multi_items())

    async def line(self) -> str | None:
        return await anext(self._lines, None)

    async def read(self) -> bytes:
        return await self._response.aread()

    async def close(self) -> None:
        await self._response.aclose()


async def open_stream(client: Any, url: str, content: bytes, headers: list[tuple[str, str]]) -> Reply:
    request = client.build_request("POST", url, content=content, headers=headers)
    return Reply(await client.send(request, stream=True))


async def post(client: Any, url: str, content: bytes, headers: list[tuple[str, str]]) -> tuple[int, list[tuple[str, str]], bytes]:
    response = await client.post(url, content=content, headers=headers)
    return response.status_code, list(response.headers.multi_items()), response.content
