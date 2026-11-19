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
import importlib
import importlib.util
import zlib
from collections.abc import Iterator
from typing import Any

import httpx

#: What a read that passed its limit answers instead of the body or the line:
#: the extension says which limit (``HttpOptions``) and the rest is not read.
PAST_LIMIT = False


#: The most decoded bytes one piece of a body brings: a compressed piece is
#: inflated this much at a time, so a body that inflates without end is never
#: held whole between two looks at its size.
_PIECE = 1 << 20


class _Zlib:
    """``gzip`` and ``deflate`` as ``httpx`` reads them (``GZipDecoder``,
    ``DeflateDecoder``: the same ``zlib`` modes, a zlib-wrapped deflate tried
    first and a raw one on its error), a bounded piece at a time."""

    def __init__(self, gzip: bool, request: Any) -> None:
        self._request = request
        self._retry = not gzip
        self._z = zlib.decompressobj(zlib.MAX_WBITS | 16 if gzip else zlib.MAX_WBITS)

    def feed(self, data: bytes) -> Iterator[bytes]:
        while True:
            try:
                out = self._z.decompress(data, _PIECE)
            except zlib.error as exc:
                if self._retry:
                    self._z, self._retry = zlib.decompressobj(-zlib.MAX_WBITS), False
                    continue
                raise httpx.DecodingError(str(exc), request=self._request) from exc
            self._retry = False
            data = self._z.unconsumed_tail
            if out:
                yield out
            if not data and len(out) < _PIECE:
                return

    def flush(self) -> Iterator[bytes]:
        try:
            tail = self._z.flush()
        except zlib.error as exc:  # pragma: no cover - flush after a whole stream
            raise httpx.DecodingError(str(exc), request=self._request) from exc
        if tail:
            yield tail


class _Brotli:
    """``br`` with the ``brotli`` module's bounded output
    (``Decompressor.process(data, output_buffer_limit=...)``)."""

    def __init__(self, module: Any, request: Any) -> None:
        self._request = request
        self._error = getattr(module, "error", Exception)
        self._d = module.Decompressor()

    def feed(self, data: bytes) -> Iterator[bytes]:
        while True:
            try:
                out = self._d.process(data, output_buffer_limit=_PIECE)
            except self._error as exc:
                raise httpx.DecodingError(str(exc), request=self._request) from exc
            data = b""
            if out:
                yield out
            if self._d.can_accept_more_data():
                return

    def flush(self) -> Iterator[bytes]:
        return iter(())


class _Zstd:
    """``zstd`` with the standard library's bounded output
    (``compression.zstd.ZstdDecompressor.decompress(data, max_length)``),
    frame after frame as ``httpx`` reads them."""

    def __init__(self, module: Any, request: Any) -> None:
        self._module = module
        self._request = request
        self._d = module.ZstdDecompressor()

    def feed(self, data: bytes) -> Iterator[bytes]:
        while True:
            try:
                out = self._d.decompress(data, _PIECE)
            except self._module.ZstdError as exc:
                raise httpx.DecodingError(str(exc), request=self._request) from exc
            data = b""
            if out:
                yield out
            if self._d.eof:
                rest = self._d.unused_data
                self._d = self._module.ZstdDecompressor()
                if not rest:
                    return
                data = rest
                continue
            if self._d.needs_input:
                return

    def flush(self) -> Iterator[bytes]:
        return iter(())


def _brotli() -> tuple[Any, bool] | None:
    """The module ``httpx`` reads ``br`` with, if one is installed, and
    whether it inflates a bounded piece at a time."""
    for name in ("brotli", "brotlicffi"):
        if importlib.util.find_spec(name) is not None:
            module = importlib.import_module(name)
            bounded = name == "brotli" and hasattr(module.Decompressor(), "can_accept_more_data")
            return module, bounded
    return None


def _zstd() -> tuple[Any, bool] | None:
    """The module that reads ``zstd`` bounded (the standard library's, 3.14
    and later) and whether ``httpx`` reads ``zstd`` at all (``zstandard``
    installed)."""
    httpx_reads = importlib.util.find_spec("zstandard") is not None
    try:
        from compression import zstd  # type: ignore[import-not-found]
    except ImportError:
        zstd = None
    if not httpx_reads:
        return None
    return zstd, zstd is not None


def _decoders(response: Any) -> list[Any]:
    """A bounded decoder for each encoding of the response that ``httpx``
    decodes, outermost first (the order the encodings are undone in).

    ``httpx`` skips an encoding it has no decoder for (the body reaches the
    caller as it came), and so do these. One it decodes that has no bounded
    decoder here (``br`` without ``brotli`` 1.1's bounded output, ``zstd``
    before Python 3.14) is refused loudly: ``httpx`` would inflate each piece
    the socket gave whole, without a limit.
    """
    decoders: list[Any] = []
    for value in response.headers.get_list("content-encoding", split_commas=True):
        value = value.strip().lower()
        if value == "gzip":
            decoders.append(_Zlib(True, response.request))
        elif value == "deflate":
            decoders.append(_Zlib(False, response.request))
        elif value == "br" and (found := _brotli()) is not None:
            module, bounded = found
            if not bounded:
                raise httpx.DecodingError(
                    "a 'br' body is not read: the installed brotli module cannot inflate it a "
                    "bounded piece at a time (brotli 1.1 or later can)",
                    request=response.request,
                )
            decoders.append(_Brotli(module, response.request))
        elif value == "zstd" and (found := _zstd()) is not None:
            module, bounded = found
            if not bounded:
                raise httpx.DecodingError(
                    "a 'zstd' body is not read: no zstd decoder of this Python inflates it a "
                    "bounded piece at a time (compression.zstd, Python 3.14 or later)",
                    request=response.request,
                )
            decoders.append(_Zstd(module, response.request))
    decoders.reverse()
    return decoders


def _through(decoders: list[Any], at: int, data: bytes) -> Iterator[bytes]:
    if at == len(decoders):
        if data:
            yield data
        return
    for out in decoders[at].feed(data):
        yield from _through(decoders, at + 1, out)


def _flushed(decoders: list[Any]) -> Iterator[bytes]:
    for at, decoder in enumerate(decoders):
        for out in decoder.flush():
            yield from _through(decoders, at + 1, out)


async def _pieces(response: Any) -> Any:
    """The decoded body, piece by piece, no piece above ``_PIECE`` bytes.

    ``aiter_bytes`` inflates each piece the socket gave whole (64 KiB of a
    gzip bomb is 64 MiB); every encoding ``httpx`` decodes, and every chain of
    them (``gzip, br``), is undone here from the raw bytes instead, each stage
    a bounded piece at a time, so no stage holds more than one piece.
    """
    if response.is_stream_consumed:
        # Already read, and decoded, by ``httpx`` (a response built with its
        # content, as ``MockTransport`` answers): it is in memory as it is.
        async for piece in response.aiter_bytes():
            yield piece
        return
    decoders = _decoders(response)
    async for raw in response.aiter_raw():
        for piece in _through(decoders, 0, raw):
            yield piece
    for piece in _flushed(decoders):
        yield piece


class _Lines:
    """``str.splitlines`` of a text that comes piece by piece, as ``httpx``'s
    ``aiter_lines`` splits it: a ``\\r`` at the end of a piece waits for the
    next one (a ``\\r\\n`` split between two), a line without its end is held
    (``buffer``) until it ends or the text does."""

    _ENDS = "\n\r\x0b\x0c\x1c\x1d\x1e\x85\u2028\u2029"

    def __init__(self) -> None:
        self.buffer: list[str] = []
        self._cr = False

    def decode(self, text: str) -> list[str]:
        if self._cr:
            text = "\r" + text
            self._cr = False
        if text.endswith("\r"):
            self._cr = True
            text = text[:-1]
        if not text:
            return []
        ended = text[-1] in self._ENDS
        lines = text.splitlines()
        if len(lines) == 1 and not ended:
            self.buffer.append(lines[0])
            return []
        if self.buffer:
            lines = ["".join(self.buffer) + lines[0], *lines[1:]]
            self.buffer = []
        if not ended:
            self.buffer = [lines.pop()]
        return lines

    def flush(self) -> list[str]:
        if not self.buffer and not self._cr:
            return []
        lines = ["".join(self.buffer)]
        self.buffer = []
        self._cr = False
        return lines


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
        # (``_Lines`` splits as ``httpx``'s line decoder does, without its
        # private module.)
        decoder = _Lines()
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
