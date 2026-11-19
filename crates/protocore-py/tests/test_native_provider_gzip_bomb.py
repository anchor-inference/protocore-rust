# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A compressed body that inflates past the limits, through both clients.

A server sends a small gzip body (``content-encoding: gzip``) that inflates
to far more than ``HttpOptions`` allows. The native client counts decoded
bytes as it reads; a host's ``httpx`` client (``client=``) now reads the body
piece by piece within the limit too, where it used to hold the whole
inflated body before the limit was looked at. In each case the call fails
with the ``LLMProviderError`` naming the limit (a refusal: the error its
status gives, read from the head of the body), and the client process's
peak resident set grows by a bounded amount (measured in a child process:
``VmHWM`` reset through ``/proc/self/clear_refs``).

Run as a script (``python test_native_provider_gzip_bomb.py <MiB>``) it
prints the measurement for a body of that many inflated MiB.
"""
from __future__ import annotations

import gzip
import json
import os
import subprocess
import sys
import zlib
from pathlib import Path

import pytest

pytest.importorskip("httpx")

#: How much the peak resident set may grow across one refused call: the
#: limit (16 MiB in the child), the decoded pieces in flight and, for a
#: refusal, the text of its error (measured 18-58 MiB at 10 GiB inflated).
_PEAK_GROWTH_LIMIT_KIB = 96 * 1024

_CHILD = r'''
import asyncio, gzip, os, resource, sys, time, zlib
sys.path.insert(0, {tests!r})
import httpx
from protocore.contracts.llm import LLMProviderError
from protocore.native.openai import HttpOptions, NativeOpenAICompatibleProvider
from protocore.providers.openai_compat import EndpointSpec
from test_native_provider_server import REQUEST

INFLATED = {inflated}
KIND = {kind!r}
STREAM = {stream!r}

def bomb():
    # gzip of INFLATED zero bytes, made piece by piece.
    out = [b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\xff"]
    z = zlib.compressobj(9, zlib.DEFLATED, -15)
    piece = bytes(1 << 20)
    crc = 0
    for _ in range(INFLATED >> 20):
        out.append(z.compress(piece))
        crc = zlib.crc32(piece, crc)
    out.append(z.flush())
    out.append(crc.to_bytes(4, "little") + (INFLATED & 0xFFFFFFFF).to_bytes(4, "little"))
    return b"".join(out)

BODY = bomb()

async def handle(reader, writer):
    try:
        await reader.readuntil(b"\r\n\r\n")
        # the request body is small; read what is there
        await asyncio.sleep(0.01)
        kind = "text/event-stream" if STREAM else "application/json"
        status = 500 if KIND.endswith("refusal") else 200
        writer.write(
            f"HTTP/1.1 {{status}} X\r\ncontent-type: {{kind}}\r\ncontent-encoding: gzip\r\n"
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
    spec = EndpointSpec(name="bomb", base_url=f"http://127.0.0.1:{{port}}/v1",
                        timeout_seconds=600, connect_timeout_seconds=5)
    limits = HttpOptions(max_response_bytes=16 << 20, max_error_body_bytes=16 << 20,
                         max_sse_event_bytes=16 << 20)
    client = httpx.AsyncClient() if KIND.startswith("host") else None
    kwargs = {{"http": limits}}
    if client is not None:
        kwargs["client"] = client
    provider = NativeOpenAICompatibleProvider(spec, **kwargs)
    with open("/proc/self/clear_refs", "w") as refs:
        refs.write("5")
    before = kib("VmRSS")
    cpu = resource.getrusage(resource.RUSAGE_SELF)
    started = time.monotonic()
    error = None
    try:
        if STREAM:
            async for _ in provider.stream_with_tools(REQUEST):
                pass
        else:
            await provider.complete_text(REQUEST)
    except BaseException as exc:
        error = exc
    wall = time.monotonic() - started
    after = resource.getrusage(resource.RUSAGE_SELF)
    print("error", type(error).__name__, str(error)[:200])
    print("growth_kib", kib("VmHWM") - before)
    print("cpu_s", round((after.ru_utime - cpu.ru_utime) + (after.ru_stime - cpu.ru_stime), 3))
    print("wall_s", round(wall, 3))
    print("compressed_bytes", len(BODY))
    await provider.aclose()
    if client is not None:
        await client.aclose()
    server.close()

asyncio.run(main())
'''


def measure(kind: str, stream: bool, inflated: int) -> dict[str, str]:
    script = _CHILD.format(
        tests=str(Path(__file__).parent), inflated=inflated, kind=kind, stream=stream
    )
    out = subprocess.run(
        [sys.executable, "-P", "-c", script],
        capture_output=True,
        text=True,
        timeout=1800,
        env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
    )
    assert out.returncode == 0, (out.returncode, out.stderr[-3000:])
    return dict(line.split(" ", 1) for line in out.stdout.splitlines())


CASES = [
    ("native", False, "max_response_bytes"),
    ("native", True, "max_sse_event_bytes"),
    ("host", False, "max_response_bytes"),
    ("host", True, "max_sse_event_bytes"),
    ("native-refusal", False, "HTTP 500"),
    ("host-refusal", False, "HTTP 500"),
    ("host-refusal", True, "HTTP 500"),
]


@pytest.mark.skipif(not Path("/proc/self/clear_refs").exists(), reason="needs Linux /proc")
@pytest.mark.parametrize(("kind", "stream", "option"), CASES, ids=[f"{c[0]}-{c[1]}" for c in CASES])
def test_a_body_that_inflates_past_the_limit_stops_at_it(kind: str, stream: bool, option: str) -> None:
    got = measure(kind, stream, 1 << 30)
    assert got["error"].startswith("LLMProviderError"), got
    if option.startswith("HTTP"):
        # A refusal is read to the head its classification needs.
        assert option in got["error"], got
    else:
        assert f"(HttpOptions.{option}); the rest was not read" in got["error"], got
    assert int(got["growth_kib"]) < _PEAK_GROWTH_LIMIT_KIB, got


_ANSWER = {"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}],
           "usage": {"prompt_tokens": 3, "completion_tokens": 1}}
_EVENTS = "".join(
    f"data: {json.dumps(chunk)}\n\n"
    for chunk in (
        {"choices": [{"delta": {"content": "h\u00e9"}}]},
        {"choices": [{"delta": {"content": "llo"}, "finish_reason": "stop"}]},
        {"choices": [], "usage": {"prompt_tokens": 2, "completion_tokens": 2}},
    )
) + "data: [DONE]\n\n"


def _encoded(raw: bytes, encoding: str) -> bytes:
    if encoding == "gzip":
        return gzip.compress(raw)
    if encoding == "deflate":
        return zlib.compress(raw)
    if encoding == "raw-deflate":
        packer = zlib.compressobj(9, zlib.DEFLATED, -15)
        return packer.compress(raw) + packer.flush()
    return raw


@pytest.mark.parametrize("encoding", ["identity", "gzip", "deflate", "raw-deflate"])
async def test_a_host_client_reads_each_encoding_as_httpx_does(encoding: str) -> None:
    # A real socket, so that the body reaches the helper raw, in pieces.
    import asyncio

    import httpx
    from protocore.native.openai import NativeOpenAICompatibleProvider
    from protocore.providers.openai_compat import EndpointSpec

    from test_native_provider_server import REQUEST

    header = "deflate" if encoding == "raw-deflate" else encoding

    async def handle(reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        head = await reader.readuntil(b"\r\n\r\n")
        length = int([h.split(b":")[1] for h in head.split(b"\r\n") if h.lower().startswith(b"content-length")][0])
        stream = json.loads(await reader.readexactly(length)).get("stream")
        raw = _EVENTS.encode() if stream else json.dumps(_ANSWER).encode()
        body = _encoded(raw, encoding)
        kind = "text/event-stream" if stream else "application/json"
        extra = "" if header == "identity" else f"content-encoding: {header}\r\n"
        writer.write(
            f"HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\n{extra}content-length: {len(body)}\r\n"
            "connection: close\r\n\r\n".encode()
        )
        for at in range(0, len(body), 7):  # small pieces: a split inflate
            writer.write(body[at : at + 7])
            await writer.drain()
        writer.close()

    server = await asyncio.start_server(handle, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    client = httpx.AsyncClient()
    provider = NativeOpenAICompatibleProvider(
        EndpointSpec(name="enc", base_url=f"http://127.0.0.1:{port}/v1"), client=client
    )
    try:
        assert (await provider.complete_text(REQUEST)).message.text == "ok"
        text = "".join(
            delta.content or "" for delta in [d async for d in provider.stream_with_tools(REQUEST)]
        )
        assert text == "h\u00e9llo", text
    finally:
        await provider.aclose()
        await client.aclose()
        server.close()


if __name__ == "__main__":
    mib = int(sys.argv[1]) if len(sys.argv) > 1 else 1024
    for kind, stream, _ in CASES:
        got = measure(kind, stream, mib << 20)
        got["error"] = got["error"][:110]
        print(kind, "stream" if stream else "json", got)
