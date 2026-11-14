# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Run the pin's provider tests on the native provider.

The pin's tests talk to ``httpx.MockTransport``; the native client does not use
``httpx``. This pytest plugin puts a real socket in between: every provider the
tests build (``tests.unit.providers._openai_support.provider`` and
``OpenAICompatibleProvider(..., client=server.client())``) becomes a
``NativeOpenAICompatibleProvider`` whose endpoint is a ``SocketFakeServer`` on
127.0.0.1. The server speaks the smallest HTTP/1.1 that does the job, builds an
``httpx.Request`` from the bytes it was sent, calls the handler the test
already has (``FakeServer.__call__``) and sends the ``httpx.Response`` back,
chunk by chunk:

* an ``httpx.Response`` is its status, its headers and its body as it comes
  out of the body iterator, so a body that stalls, or breaks after a chunk,
  stalls or breaks the socket;
* a handler that raises ``httpx.ConnectError``, ``RemoteProtocolError`` or
  ``ReadError`` closes the socket before any response; ``httpx.ReadTimeout``
  (any ``httpx.TimeoutException``) says nothing and keeps the socket open;
* any other exception is kept in ``server.failures`` and the socket is closed;
* a connection is kept alive and serves the next request after a response
  sent whole (unless the request asks ``connection: close``, or
  ``PIN_KEEP_ALIVE=0``), so the provider's pool reuses its connections as it
  does against a model server.

The request the handler sees has the URL of the endpoint the test configured
(host and port included), not the loopback port.

With ``PIN_MODE=client`` the sockets are left out: the provider is given the
test's own ``httpx.AsyncClient`` (``client=``) and sends through it, as the
reference does; that run is about the native provider's use of a client of the
host.

The plugin must be loaded before the tests are collected and must import
``protocore`` before the pinned tree is put on ``sys.path`` (the tests' own
``protocore`` is the reference package; this run is about the wheel).
"""
from __future__ import annotations

import asyncio
import dataclasses
import os
import socket
import sys
import threading
from collections.abc import Awaitable, Callable
from typing import Any
from urllib.parse import urlsplit

import httpx
import pytest

import protocore  # noqa: F401  (the wheel's, before the pinned root is on the path)
from protocore.native.openai import NativeOpenAICompatibleProvider
from protocore.providers import openai_compat as _facade

Handler = Callable[[httpx.Request], Awaitable[httpx.Response]]

#: ``socket`` (the default) or ``client``.
MODE = os.environ.get("PIN_MODE", "socket")
#: Whether a socket serves the next request after a response
#: (``PIN_KEEP_ALIVE=0``: one request per connection, ``connection: close``).
KEEP_ALIVE = os.environ.get("PIN_KEEP_ALIVE", "1") != "0"

#: Requests served, connections accepted, and requests that came on a
#: connection which had served one before: written beside ``PIN_REPORT``.
CONNECTIONS = {"requests": 0, "connections": 0, "reused": 0}

#: Every server of the running test; closed after it.
_SERVERS: list[SocketFakeServer] = []
_THREAD_LOOP: asyncio.AbstractEventLoop | None = None


def _background_loop() -> asyncio.AbstractEventLoop:
    """A loop on its own thread, for a provider built outside any running loop."""
    global _THREAD_LOOP
    if _THREAD_LOOP is None:
        loop = asyncio.new_event_loop()
        ready = threading.Event()

        def run() -> None:
            asyncio.set_event_loop(loop)
            loop.call_soon(ready.set)
            loop.run_forever()

        threading.Thread(target=run, name="pin-fake-server", daemon=True).start()
        ready.wait()
        _THREAD_LOOP = loop
    return _THREAD_LOOP


class SocketFakeServer:
    """Serves a ``FakeServer`` handler on a real socket."""

    def __init__(self, handler: Handler, origin: str) -> None:
        self.handler = handler
        parts = urlsplit(origin)
        # What the test configured, host and port included; the path is the request's own.
        self.origin = f"{parts.scheme}://{parts.netloc}"
        self.failures: list[BaseException] = []
        self._sock = socket.socket()
        self._sock.bind(("127.0.0.1", 0))
        self._sock.listen(64)
        self._sock.setblocking(False)
        self.port = self._sock.getsockname()[1]
        self._writers: set[asyncio.StreamWriter] = set()
        try:
            loop = asyncio.get_running_loop()
            self._server_task: asyncio.Future[Any] = loop.create_task(self._start())
        except RuntimeError:
            loop = _background_loop()
            self._server_task = asyncio.run_coroutine_threadsafe(self._start(), loop)  # type: ignore[assignment]
        self._loop = loop
        self._server: asyncio.AbstractServer | None = None
        _SERVERS.append(self)

    async def _start(self) -> None:
        self._server = await asyncio.start_server(self._serve, sock=self._sock)

    def close(self) -> None:
        def stop() -> None:
            if self._server is not None:
                self._server.close()
            for writer in list(self._writers):
                writer.transport.abort()

        if self._loop.is_closed():
            return
        try:
            if self._loop.is_running() and threading.current_thread() is not getattr(self._loop, "_thread", None):
                self._loop.call_soon_threadsafe(stop)
            else:
                stop()
        except RuntimeError:
            pass

    # -- one connection -------------------------------------------------------

    async def _serve(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self._writers.add(writer)
        CONNECTIONS["connections"] += 1
        served = 0
        try:
            # One request after another on the connection while both sides
            # keep it alive (KEEP_ALIVE), as a model server does: the provider's
            # pool then reuses it, which is the path a run takes in production.
            while True:
                request = await self._read_request(reader)
                if request is None:
                    return
                CONNECTIONS["requests"] += 1
                CONNECTIONS["reused"] += served > 0
                served += 1
                try:
                    response = await self.handler(request)
                except (httpx.ConnectError, httpx.RemoteProtocolError, httpx.ReadError, httpx.WriteError):
                    writer.transport.abort()
                    return
                except httpx.TimeoutException:
                    await reader.read()  # says nothing until the client gives up
                    return
                except asyncio.CancelledError:
                    raise
                except BaseException as exc:  # noqa: BLE001
                    self.failures.append(exc)
                    writer.transport.abort()
                    return
                keep = KEEP_ALIVE and request.headers.get("connection", "").lower() != "close"
                if not await self._write_response(writer, response, keep=keep) or not keep:
                    return
        except (ConnectionError, asyncio.IncompleteReadError):
            pass
        finally:
            self._writers.discard(writer)
            if not writer.transport.is_closing():
                writer.close()

    async def _read_request(self, reader: asyncio.StreamReader) -> httpx.Request | None:
        try:
            head = await reader.readuntil(b"\r\n\r\n")
        except asyncio.IncompleteReadError:
            return None
        lines = head.decode("latin-1").split("\r\n")
        method, target, _ = lines[0].split(" ", 2)
        headers: list[tuple[str, str]] = []
        for line in lines[1:]:
            if not line:
                continue
            name, _, value = line.partition(":")
            headers.append((name.strip(), value.strip()))
        lookup = {name.lower(): value for name, value in headers}
        if lookup.get("transfer-encoding", "").lower() == "chunked":
            body = b""
            while True:
                size = int((await reader.readline()).strip() or b"0", 16)
                if size == 0:
                    await reader.readline()
                    break
                body += await reader.readexactly(size)
                await reader.readexactly(2)
        else:
            body = await reader.readexactly(int(lookup.get("content-length", "0")))
        url = self.origin + target
        keep = [(n, v) for n, v in headers if n.lower() not in {"host", "content-length"}]
        parts = urlsplit(url)
        return httpx.Request(method, url, headers=[("host", parts.netloc), *keep], content=body)

    async def _write_response(self, writer: asyncio.StreamWriter, response: httpx.Response, *, keep: bool) -> bool:
        """Send ``response``; ``True`` when it went out whole (the connection may serve the next request)."""
        sized = "content-length" in response.headers
        head = [f"HTTP/1.1 {response.status_code} {response.reason_phrase or 'X'}"]
        for name, value in response.headers.multi_items():
            if name.lower() in {"transfer-encoding", "connection"}:
                continue
            head.append(f"{name}: {value}")
        if not sized:
            head.append("transfer-encoding: chunked")
        head.append("connection: keep-alive" if keep else "connection: close")
        writer.write(("\r\n".join(head) + "\r\n\r\n").encode("latin-1"))
        await writer.drain()
        try:
            async for chunk in _body(response):
                if not chunk:
                    continue
                writer.write(chunk if sized else f"{len(chunk):x}\r\n".encode() + chunk + b"\r\n")
                await writer.drain()
        except (httpx.ReadError, httpx.RemoteProtocolError, httpx.ConnectError):
            writer.transport.abort()
            return False
        except httpx.TimeoutException:
            await asyncio.sleep(3600)
            return False
        if not sized:
            writer.write(b"0\r\n\r\n")
        await writer.drain()
        return True


async def _body(response: httpx.Response) -> Any:
    """The body as the handler's response gives it: a response built from bytes
    has been read already, one built from an iterator yields as it is pulled."""
    if hasattr(response, "_content"):
        yield response.content
        return
    async for chunk in response.aiter_raw():
        yield chunk


def _handler_of(client: httpx.AsyncClient | None, server: Any) -> Handler:
    if server is not None:
        return server
    transport = getattr(client, "_transport", None)
    handler = getattr(transport, "handler", None)
    if handler is None:
        raise RuntimeError("the pin's tests build providers over httpx.MockTransport only")
    return handler


#: A handler that raises ``httpx.ReadTimeout`` says nothing and the socket stays
#: open; the read timeout of the endpoint is what ends the wait, and the tests
#: do not set one that is short, so the native endpoint gets this.
STALL_READ_TIMEOUT_SECONDS = 0.5


def _native(endpoint: Any, handler: Handler, **kwargs: Any) -> NativeOpenAICompatibleProvider:
    if MODE == "client":
        client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
        return NativeOpenAICompatibleProvider(endpoint, client=client, **kwargs)
    served = SocketFakeServer(handler, endpoint.base_url)
    counting = endpoint.tokenize_url
    if counting:
        # The counting routes may live on another origin; the same handler answers there.
        other = SocketFakeServer(handler, counting)
        counting = f"http://127.0.0.1:{other.port}" + urlsplit(counting).path
    spec = dataclasses.replace(
        endpoint,
        base_url=f"http://127.0.0.1:{served.port}" + urlsplit(endpoint.base_url).path,
        timeout_seconds=min(endpoint.timeout_seconds, STALL_READ_TIMEOUT_SECONDS),
        tokenize_url=counting,
    )
    provider = NativeOpenAICompatibleProvider(spec, **kwargs)
    provider.server = served  # type: ignore[attr-defined]
    return provider


class PinProvider(NativeOpenAICompatibleProvider):
    """``OpenAICompatibleProvider(endpoint, client=server.client(), ...)`` over a socket."""

    def __new__(cls, endpoint: Any, *, client: httpx.AsyncClient | None = None, **kwargs: Any) -> PinProvider:  # type: ignore[misc]
        if MODE == "client":
            return NativeOpenAICompatibleProvider(endpoint, client=client, **kwargs)  # type: ignore[return-value]
        return _native(endpoint, _handler_of(client, None), **kwargs)  # type: ignore[return-value]

    def __init__(self, *args: Any, **kwargs: Any) -> None:  # the native __init__ ran in __new__
        pass


def pytest_configure(config: pytest.Config) -> None:
    # The facade's class stands for the reference's in every module the tests import it from.
    _facade.OpenAICompatibleProvider = PinProvider  # type: ignore[misc,assignment]
    sys.modules["protocore.providers.openai_compat.provider"].OpenAICompatibleProvider = PinProvider  # type: ignore[attr-defined]
    for root in config.rootpath, :
        if str(root) not in sys.path:
            sys.path.append(str(root))
    import tests.unit.providers._openai_support as support  # noqa: PLC0415

    def provider(server: Any, *, capabilities: Any = None, **overrides: Any) -> NativeOpenAICompatibleProvider:
        if capabilities is not None:
            overrides["capabilities"] = capabilities
        observers = {key: overrides.pop(key) for key in ("on_usage", "on_failure", "image_loader") if key in overrides}
        return _native(support.endpoint(**overrides), server, **observers)

    support.provider = provider  # type: ignore[assignment]


@pytest.fixture(autouse=True)
def _close_fake_servers() -> Any:
    yield
    for served in _SERVERS:
        served.close()
    _SERVERS.clear()


_OUTCOMES: dict[str, tuple[str, str]] = {}


def pytest_runtest_logreport(report: pytest.TestReport) -> None:
    """One outcome per node, with the failure's last line: ``PIN_REPORT`` names the file."""
    if report.when == "call" or (report.failed and report.when in {"setup", "teardown"}):
        message = ""
        if report.failed:
            crash = getattr(report.longrepr, "reprcrash", None)
            message = crash.message if crash is not None else str(report.longrepr)[-400:]
        _OUTCOMES[report.nodeid] = ("FAILED" if report.failed else "SKIPPED" if report.skipped else "PASSED", message)


def pytest_sessionfinish(session: pytest.Session) -> None:
    import json  # noqa: PLC0415
    import os  # noqa: PLC0415

    target = os.environ.get("PIN_REPORT")
    if target:
        with open(target, "w", encoding="utf-8") as handle:
            json.dump(_OUTCOMES, handle)
        with open(target + ".connections.json", "w", encoding="utf-8") as handle:
            json.dump({**CONNECTIONS, "keep_alive": KEEP_ALIVE}, handle)
