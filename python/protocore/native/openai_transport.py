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

import codecs
import zlib
from typing import Any

import httpx
from httpx._decoders import LineDecoder

#: What a read that passed its limit answers instead of the body or the line:
#: the extension says which limit (``HttpOptions``) and the rest is not read.
PAST_LIMIT = False


#: The most decoded bytes one piece of a body brings: a compressed piece is
#: inflated this much at a time, so a body that inflates without end is never
#: held whole between two looks at its size.
_PIECE = 1 << 20


async def _pieces(response: Any) -> Any:
    """The decoded body, piece by piece, no piece above ``_PIECE`` bytes.

    ``aiter_bytes`` inflates each piece the socket gave whole (64 KiB of a
    gzip bomb is 64 MiB); a ``gzip`` or ``deflate`` body is inflated here
    from the raw bytes instead, as ``httpx`` inflates it (the same
    ``zlib`` modes, ``DecodingError`` on a broken stream), a bounded piece at
    a time. Any other encoding is left to ``httpx``.
    """
    encoding = response.headers.get("content-encoding", "").strip().lower()
    if hasattr(response, "_content"):
        # Already read, and decoded, by ``httpx`` (a response built with its
        # content, as ``MockTransport`` answers): it is in memory as it is.
        async for piece in response.aiter_bytes():
            yield piece
        return
    if encoding in ("gzip", "x-gzip"):
        inflate: Any = zlib.decompressobj(zlib.MAX_WBITS | 16)
        first: bool | None = None
    elif encoding == "deflate":
        inflate = zlib.decompressobj()
        first = True
    else:
        async for piece in response.aiter_bytes():
            yield piece
        return
    async for raw in response.aiter_raw():
        data = raw
        while True:
            try:
                out = inflate.decompress(data, _PIECE)
            except zlib.error as exc:
                if first:
                    # ``DeflateDecoder``: a raw deflate stream on the second try.
                    inflate, first = zlib.decompressobj(-zlib.MAX_WBITS), False
                    continue
                raise httpx.DecodingError(str(exc), request=response.request) from exc
            if first:
                first = False
            data = inflate.unconsumed_tail
            if out:
                yield out
            if not data and len(out) < _PIECE:
                break
    try:
        tail = inflate.flush()
    except zlib.error as exc:  # pragma: no cover - flush after a whole stream
        raise httpx.DecodingError(str(exc), request=response.request) from exc
    if tail:
        yield tail


async def _read_within(response: Any, limit: int, *, head: bool = False) -> bytes | bool:
    """The body, decoded piece by piece and held to ``limit`` bytes as it is read.

    ``aread`` holds the whole body (a decompressed one included) before a
    caller can look at its size; this stops at the first piece past the
    limit, so a body without end, or one that inflates without end, costs at
    most the limit and one decoded piece. Past the limit it answers
    ``PAST_LIMIT``, or with ``head`` (a refusal, classified by its status and
    the head of its text) the first ``limit`` bytes.
    """
    pieces: list[bytes] = []
    size = 0
    async for piece in _pieces(response):
        if size + len(piece) > limit:
            if head:
                pieces.append(piece[: limit - size])
                return b"".join(pieces)
            return PAST_LIMIT
        size += len(piece)
        pieces.append(piece)
    return b"".join(pieces)


def _utf8_len(parts: list[str]) -> int:
    return sum(len(part.encode("utf-8", "surrogatepass")) for part in parts)


class Reply:
    """A response opened with ``send(stream=True)`` and the lines of its body."""

    __slots__ = ("_lines", "_refusal_limit", "_response", "headers", "status")

    def __init__(self, response: Any, line_limit: int, refusal_limit: int) -> None:
        self._response = response
        self._lines = self._iter_lines(line_limit)
        self._refusal_limit = refusal_limit
        self.status: int = response.status_code
        self.headers: list[tuple[str, str]] = list(response.headers.multi_items())

    async def _iter_lines(self, limit: int) -> Any:
        # ``aiter_lines``, with the line it is still collecting held to
        # ``limit`` bytes: ``httpx`` keeps a line without a newline whole.
        decoder = LineDecoder()
        # ``aiter_text``: the charset of the response, ``utf-8`` without one,
        # undecodable bytes replaced.
        text_decoder = codecs.getincrementaldecoder(self._response.encoding or "utf-8")(
            errors="replace"
        )
        async for piece in _pieces(self._response):
            text = text_decoder.decode(piece)
            if not text:
                continue
            for line in decoder.decode(text):
                if len(line) > limit // 4 and _utf8_len([line]) > limit:
                    yield PAST_LIMIT
                    return
                yield line
            buffered = decoder.buffer
            if buffered and sum(map(len, buffered)) > limit // 4 and _utf8_len(buffered) > limit:
                yield PAST_LIMIT
                return
        text = text_decoder.decode(b"", True)
        lines = decoder.decode(text) if text else []
        for line in [*lines, *decoder.flush()]:
            yield line

    async def line(self) -> str | bool | None:
        return await anext(self._lines, None)

    async def read(self) -> bytes | bool:
        return await _read_within(self._response, self._refusal_limit, head=True)

    async def close(self) -> None:
        await self._response.aclose()


async def open_stream(
    client: Any,
    url: str,
    content: bytes,
    headers: list[tuple[str, str]],
    line_limit: int,
    refusal_limit: int,
) -> Reply:
    request = client.build_request("POST", url, content=content, headers=headers)
    return Reply(await client.send(request, stream=True), line_limit, refusal_limit)


async def post(
    client: Any,
    url: str,
    content: bytes,
    headers: list[tuple[str, str]],
    response_limit: int,
    refusal_limit: int,
) -> tuple[int, list[tuple[str, str]], bytes | bool]:
    """``client.post``, with the body read within its limit (by the status)."""
    request = client.build_request("POST", url, content=content, headers=headers)
    response = await client.send(request, stream=True)
    try:
        refusal = response.status_code >= 400
        body = await _read_within(
            response, refusal_limit if refusal else response_limit, head=refusal
        )
    finally:
        await response.aclose()
    return response.status_code, list(response.headers.multi_items()), body
