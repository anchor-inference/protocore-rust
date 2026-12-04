# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Every content encoding of a host client's body is read a bounded piece at a time.

``NativeOpenAICompatibleProvider(client=...)`` reads a host's ``httpx`` body
through ``protocore.native.openai_transport`` within ``HttpOptions``
(deviation 14 of ``docs/native.md``). ``aiter_bytes`` would inflate each
piece the socket gave whole, so every encoding ``httpx`` decodes - and every
chain of them (``gzip, gzip``) - is undone there from the raw bytes, a
bounded piece at a time; one ``httpx`` decodes and no bounded decoder here
can (``br`` without a bounded ``brotli``, ``zstd`` before Python 3.14) is
refused loudly; one ``httpx`` does not decode reaches the caller as it came,
as with ``httpx``. The helper uses no private module of ``httpx``.
"""
from __future__ import annotations

import ast
import asyncio
import gzip
import importlib.util
import os
import random
import re
import subprocess
import sys
import types
import zlib
from pathlib import Path
from typing import Any

import pytest

httpx = pytest.importorskip("httpx")

from protocore.native import openai_transport  # noqa: E402

_PEAK_GROWTH_LIMIT_KIB = 96 * 1024

_CHILD = r'''
import asyncio, gzip, sys, zlib
import httpx
from protocore.native import openai_transport

INFLATED = {inflated}

def gzip_stream(chunks):
    out = [b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\xff"]
    z = zlib.compressobj(9, zlib.DEFLATED, -15)
    crc = 0
    size = 0
    for piece in chunks:
        out.append(z.compress(piece))
        crc = zlib.crc32(piece, crc)
        size += len(piece)
    out.append(z.flush())
    out.append(crc.to_bytes(4, "little") + (size & 0xFFFFFFFF).to_bytes(4, "little"))
    return b"".join(out)

inner = gzip_stream(bytes(1 << 20) for _ in range(INFLATED >> 20))
BODY = gzip.compress(inner)

async def handle(reader, writer):
    try:
        await reader.readuntil(b"\r\n\r\n")
        writer.write(
            f"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-encoding: gzip, gzip\r\n"
            f"content-length: {{len(BODY)}}\r\nconnection: close\r\n\r\n".encode()
        )
        for at in range(0, len(BODY), 1 << 16):
            writer.write(BODY[at : at + (1 << 16)])
            await writer.drain()
    except (ConnectionError, asyncio.IncompleteReadError):
        pass
    finally:
        writer.close()

def kib(name):
    with open("/proc/self/status") as status:
        for line in status:
            if line.startswith(name + ":"):
                return int(line.split()[1])

async def main():
    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    async with httpx.AsyncClient() as client:
        with open("/proc/self/clear_refs", "w") as refs:
            refs.write("5")
        before = kib("VmRSS")
        status, _, body = await openai_transport.post(
            client, f"http://127.0.0.1:{{port}}/v1", b"{{}}", [], 16 << 20, 1 << 20
        )
        print("status", status)
        print("past_limit", body is openai_transport.PAST_LIMIT)
        print("growth_kib", kib("VmHWM") - before)
    server.close()

asyncio.run(main())
'''


@pytest.mark.skipif(not Path("/proc/self/clear_refs").exists(), reason="needs Linux /proc")
def test_a_chain_of_encodings_that_inflates_past_the_limit_stops_at_it() -> None:
    out = subprocess.run(
        [sys.executable, "-P", "-c", _CHILD.format(inflated=1 << 30)],
        capture_output=True, text=True, timeout=1800,
        env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
    )
    assert out.returncode == 0, out.stderr[-3000:]
    got = dict(line.split(" ", 1) for line in out.stdout.splitlines())
    assert got["past_limit"] == "True", got
    assert int(got["growth_kib"]) < _PEAK_GROWTH_LIMIT_KIB, got


_RAW = b'{"choices": [{"message": {"content": "ok"}}], "pad": "' + b"x" * 300_000 + b'"}'


def _encode(raw: bytes, encodings: list[str]) -> bytes:
    for encoding in encodings:
        if encoding == "gzip":
            raw = gzip.compress(raw)
        elif encoding == "deflate":
            raw = zlib.compress(raw)
    return raw


async def _both(header: str, body: bytes) -> tuple[Any, Any]:
    """What the helper reads and what ``httpx`` reads of one response."""

    async def handle(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        head = await reader.readuntil(b"\r\n\r\n")
        # The body is read too: a socket closed with bytes it did not read is reset, and macOS delivers the reset
        # before the response the client has not read yet (httpx.ReadError).
        length = re.search(rb"(?im)^content-length:\s*(\d+)", head)
        await reader.readexactly(int(length[1]) if length else 0)
        extra = f"content-encoding: {header}\r\n" if header else ""
        writer.write(
            f"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{extra}"
            f"content-length: {len(body)}\r\nconnection: close\r\n\r\n".encode()
        )
        for at in range(0, len(body), 5):  # small pieces: every stage split
            writer.write(body[at : at + 5])
            await writer.drain()
        writer.close()

    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    url = f"http://127.0.0.1:{port}/v1"
    try:
        async with httpx.AsyncClient() as client:
            try:
                ours: Any = (await openai_transport.post(client, url, b"{}", [], 64 << 20, 1 << 20))[2]
            except httpx.DecodingError as exc:
                ours = exc
            try:
                theirs: Any = (await client.post(url, content=b"{}")).content
            except httpx.DecodingError as exc:
                theirs = exc
    finally:
        server.close()
    return ours, theirs


@pytest.mark.parametrize(
    "encodings",
    [[], ["gzip"], ["deflate"], ["gzip", "gzip"], ["deflate", "gzip"], ["gzip", "deflate", "gzip"]],
    ids=lambda e: ",".join(e) or "identity",
)
def test_each_encoding_and_chain_reads_as_httpx_reads_it(encodings: list[str]) -> None:
    body = _encode(_RAW, encodings)
    ours, theirs = asyncio.run(_both(", ".join(encodings), body))
    assert theirs == _RAW
    assert ours == theirs


@pytest.mark.parametrize("header", ["compress", "x-gzip", "identity, gzip"])
def test_an_encoding_httpx_does_not_decode_reaches_the_caller_as_httpx_gives_it(header: str) -> None:
    body = gzip.compress(_RAW) if header.endswith("gzip") and header != "x-gzip" else _RAW
    ours, theirs = asyncio.run(_both(header, body))
    assert ours == theirs


def test_br_without_a_brotli_module_reads_as_httpx_reads_it() -> None:
    if importlib.util.find_spec("brotli") or importlib.util.find_spec("brotlicffi"):
        pytest.skip("a brotli module is installed")
    ours, theirs = asyncio.run(_both("br", _RAW))
    assert ours == theirs == _RAW


def test_br_through_a_brotli_module_without_bounded_output_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    class Decompressor:
        def process(self, data: bytes) -> bytes:
            return data

    fake = types.ModuleType("brotli")
    fake.Decompressor = Decompressor  # type: ignore[attr-defined]
    real_find = importlib.util.find_spec
    monkeypatch.setitem(sys.modules, "brotli", fake)
    monkeypatch.setattr(importlib.util, "find_spec",
                        lambda name, *a: object() if name == "brotli" else real_find(name, *a))
    ours, _ = asyncio.run(_both("br", _RAW))
    assert isinstance(ours, httpx.DecodingError), ours
    assert "'br' body is not read" in str(ours)


@pytest.mark.skipif(sys.version_info >= (3, 14), reason="Python 3.14 reads zstd bounded")
def test_zstd_httpx_would_decode_is_refused_before_python_3_14(monkeypatch: pytest.MonkeyPatch) -> None:
    real_find = importlib.util.find_spec
    monkeypatch.setattr(importlib.util, "find_spec",
                        lambda name, *a: object() if name == "zstandard" else real_find(name, *a))
    ours, _ = asyncio.run(_both("zstd", _RAW))
    assert isinstance(ours, httpx.DecodingError), ours
    assert "'zstd' body is not read" in str(ours)


def test_lines_split_as_httpx_splits_them() -> None:
    from httpx._decoders import LineDecoder  # the reference of the comparison only

    alphabet = ["a", "b", "\n", "\r", "\r\n", "\x0b", "\x1c", "\u2028", "é", " "]
    rng = random.Random(7)
    for _ in range(2000):
        text = "".join(rng.choice(alphabet) for _ in range(rng.randint(0, 40)))
        cuts = sorted(rng.sample(range(len(text) + 1), k=min(len(text) + 1, rng.randint(0, 6))))
        pieces = [text[a:b] for a, b in zip([0, *cuts], [*cuts, len(text)]) if text[a:b]]
        ours, theirs = openai_transport._Lines(), LineDecoder()
        got = [line for piece in pieces for line in ours.decode(piece)] + ours.flush()
        want = [line for piece in pieces for line in theirs.decode(piece)] + theirs.flush()
        assert got == want, (text, pieces)


def test_the_helper_imports_no_private_module_of_httpx() -> None:
    tree = ast.parse(Path(openai_transport.__file__).read_text())
    names = [a.name for n in ast.walk(tree) if isinstance(n, ast.Import) for a in n.names]
    names += [n.module or "" for n in ast.walk(tree) if isinstance(n, ast.ImportFrom)]
    attrs = [n.attr for n in ast.walk(tree) if isinstance(n, ast.Attribute)
             and isinstance(n.value, ast.Name) and n.value.id == "httpx"]
    assert not [n for n in names if n.startswith("httpx._")], names
    assert not [a for a in attrs if a.startswith("_")], attrs
    assert "_content" not in [n.attr for n in ast.walk(tree) if isinstance(n, ast.Attribute)]
