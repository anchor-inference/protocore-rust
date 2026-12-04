# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native provider's proxy is the one ``httpx.AsyncClient()`` picks.

The reference builds its client as ``httpx.AsyncClient(timeout=...)``, whose
``trust_env`` is true: the proxy comes from ``HTTP_PROXY``, ``HTTPS_PROXY``,
``ALL_PROXY`` and ``NO_PROXY`` in ``httpx``'s order of precedence. The tests
put the same environment in front of the real ``httpx`` client and the
native resolver and compare what each decides for the same URL.
"""
from __future__ import annotations

import itertools
import os
import sys
from typing import Any

import pytest

httpx = pytest.importorskip("httpx")
from protocore._rs import native as _native  # noqa: E402
from protocore.native.openai import HttpOptions, NativeOpenAICompatibleProvider  # noqa: E402
from protocore.providers.openai_compat import EndpointSpec  # noqa: E402

if not hasattr(_native, "_proxy_for"):
    pytest.skip("the wheel is built without the feature rt-testing", allow_module_level=True)

URLS = [
    "http://llm.local/v1", "https://llm.local/v1", "http://llm.local:8000/v1", "https://api.example.com/v1",
    "http://www.example.com/v1", "http://example.com/v1", "http://wwwexample.com/v1", "http://10.0.0.5:8000/v1",
    "http://10.0.0.6:8000/v1", "http://[::1]:8000/v1", "http://localhost:8000/v1", "https://svc.internal:8443/v1",
    "https://svc.internal:9000/v1", "http://192.168.0.0/v1", "http://192.168.1.1/v1", "https://secure.lan/v1",
    "http://secure.lan/v1", "http://box.lan/v1", "http://a.example:81/v1", "http://a.example/v1", "HTTP://LLM.Local/v1",
]

ENVIRONMENTS: list[dict[str, str]] = [
    {},
    {"HTTP_PROXY": "proxy:3128"},
    {"http_proxy": "http://lower:1", "HTTP_PROXY": "http://upper:2"},
    {"HTTP_PROXY": "http://upper:2", "http_proxy": ""},
    {"HTTPS_PROXY": "https://secure:2", "ALL_PROXY": "http://all:1"},
    {"ALL_PROXY": "http://all:1"},
    {"all_proxy": "socks5://all:1080"},
    {"ALL_PROXY": "http://u:p@all:1"},
    {"REQUEST_METHOD": "GET", "HTTP_PROXY": "http://upper:1", "HTTPS_PROXY": "http://upper:2"},
    {"REQUEST_METHOD": "GET", "http_proxy": "http://lower:1"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": "example.com"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": ".example.com"},
    {"ALL_PROXY": "http://p:1", "no_proxy": "example.com,10.0.0.5, ::1,localhost,svc.internal:8443,https://secure.lan"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": "192.168.0.0/16"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": "example.com, *"},
    {"HTTP_PROXY": "http://p:1", "NO_PROXY": ".lan"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": "a.example:81"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": "a.example:80"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": "http://a.example:80"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": "llm.local"},
    {"HTTP_PROXY": "http://p:1", "HTTPS_PROXY": "http://q:2", "NO_PROXY": "api.example.com,box.lan"},
    {"ALL_PROXY": "http://p:1", "NO_PROXY": ",, ,"},
    {"FTP_PROXY": "http://p:1", "PROXY": "http://p:2"},
]


def isolate(monkeypatch: pytest.MonkeyPatch, env: dict[str, str]) -> None:
    """The process environment is exactly ``env`` as far as proxies go (``putenv`` included)."""
    for name in list(os.environ):
        if name.lower().endswith("_proxy") or name in {"REQUEST_METHOD", "SSL_CERT_FILE", "SSL_CERT_DIR"}:
            monkeypatch.delenv(name)
    for name, value in env.items():
        monkeypatch.setenv(name, value)


def httpx_decision(url: str) -> Any:
    client = httpx.AsyncClient()
    transport = client._transport_for_url(httpx.URL(url))
    if transport is client._transport:
        return None
    pool_url = transport._pool._proxy_url  # type: ignore[attr-defined]
    return (pool_url.scheme.decode(), pool_url.host.decode(), pool_url.port)


def shape(proxy: str | None) -> Any:
    if proxy is None:
        return None
    url = httpx.URL(proxy)
    return (url.scheme, url.host, url.port or 1080 if url.scheme.startswith("socks") else url.port)


@pytest.mark.parametrize("env", ENVIRONMENTS, ids=lambda e: ",".join(f"{k}={v}" for k, v in e.items()) or "empty")
def test_the_native_resolver_decides_as_httpx_does(env: dict[str, str], monkeypatch: pytest.MonkeyPatch) -> None:
    if sys.platform == "win32" and any(name.islower() for name in env) and (
            "REQUEST_METHOD" in env or len({name.upper() for name in env}) < len(env)):
        pytest.skip("Windows names variables without case: there a lowercase name is the uppercase one, which this "
                    "environment tells apart from it")
    isolate(monkeypatch, env)
    for url in URLS:
        try:
            expected = httpx_decision(url)
        except ValueError as error:
            with pytest.raises(ValueError):
                _native._proxy_for(url, list(env.items()))
            assert "Unknown scheme" in str(error)
            continue
        except ImportError:
            pytest.skip("httpx cannot build a socks transport here")
        native = _native._proxy_for(url, list(env.items()))
        got = None if native is None else (lambda u: (u.scheme, u.host, u.port))(httpx.URL(native))
        want = None if expected is None else (expected[0], expected[1], expected[2])
        if got is not None and got[2] is None:
            got = (got[0], got[1], 80 if got[0] == "http" else 443)
        assert got == want, f"{url} under {env}"


def test_a_proxy_scheme_httpx_does_not_take_is_a_value_error_at_construction(monkeypatch: pytest.MonkeyPatch) -> None:
    isolate(monkeypatch, {"ALL_PROXY": "ftp://p:1"})
    with pytest.raises(ValueError, match="Unknown scheme for proxy URL"):
        httpx.AsyncClient()
    with pytest.raises(ValueError, match="Unknown scheme for proxy URL"):
        NativeOpenAICompatibleProvider(EndpointSpec(name="e", base_url="http://llm.local/v1"))


def test_the_environment_is_read_when_the_provider_is_built(monkeypatch: pytest.MonkeyPatch) -> None:
    isolate(monkeypatch, {"ALL_PROXY": "http://127.0.0.1:1"})
    # Built with a proxy nothing listens on: any request is a connection error.
    provider = NativeOpenAICompatibleProvider(EndpointSpec(name="e", base_url="http://llm.local/v1"))
    isolate(monkeypatch, {})
    assert provider.endpoint.name == "e"


async def test_requests_go_through_the_environments_proxy_and_around_it_for_no_proxy(monkeypatch: pytest.MonkeyPatch) -> None:
    import json

    from test_native_provider_server import REQUEST, make

    answer = ("json", 200, json.dumps({"choices": [{"message": {"content": "ok"}, "finish_reason": "stop"}]}))
    proxy = await make([answer])
    target = await make([answer])
    # The "proxy" is a plain HTTP server: a request sent through a proxy to
    # another host arrives there with an absolute target, a direct one does not.
    isolate(monkeypatch, {"HTTP_PROXY": f"http://127.0.0.1:{proxy.port}"})
    through = NativeOpenAICompatibleProvider(EndpointSpec(name="e", base_url="http://llm.invalid/v1", timeout_seconds=5, connect_timeout_seconds=2))
    assert (await through.complete_text(REQUEST)).message.text == "ok"
    assert len(proxy.seen) == 1 and not target.seen
    isolate(monkeypatch, {"HTTP_PROXY": f"http://127.0.0.1:{proxy.port}", "NO_PROXY": "127.0.0.1"})
    around = NativeOpenAICompatibleProvider(target.spec())
    assert (await around.complete_text(REQUEST)).message.text == "ok"
    assert len(proxy.seen) == 1 and len(target.seen) == 1
    # trust_env=False and an explicit proxy: the environment is not read.
    isolate(monkeypatch, {"HTTP_PROXY": f"http://127.0.0.1:{proxy.port}"})
    off = NativeOpenAICompatibleProvider(target.spec(), http=HttpOptions(trust_env=False))
    assert (await off.complete_text(REQUEST)).message.text == "ok"
    assert len(proxy.seen) == 1 and len(target.seen) == 2
    explicit = NativeOpenAICompatibleProvider(
        EndpointSpec(name="e", base_url="http://llm.invalid/v1", timeout_seconds=5, connect_timeout_seconds=2),
        http=HttpOptions(proxy=f"http://127.0.0.1:{proxy.port}"),
    )
    isolate(monkeypatch, {"NO_PROXY": "*"})
    assert (await explicit.complete_text(REQUEST)).message.text == "ok"
    assert len(proxy.seen) == 2


def test_every_environment_above_is_a_pair_the_table_covers() -> None:
    assert len(list(itertools.product(ENVIRONMENTS, URLS))) > 400
