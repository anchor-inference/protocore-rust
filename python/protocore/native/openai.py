# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The OpenAI-compatible provider that runs its HTTP client in the native runtime.

``NativeOpenAICompatibleProvider`` is chosen explicitly; nothing replaces
``protocore.providers.openai_compat`` behind the caller's back. It takes the
same ``EndpointSpec`` and the same arguments (``image_loader``, ``on_usage``,
``on_failure``, ``admission``, ``pricing``, ``client``) and gives the same
``LLMResponse``, ``ProviderDelta`` and errors, so a turn can switch between the
two by changing one line:

.. code-block:: python

    from protocore.native.openai import NativeOpenAICompatibleProvider
    from protocore.providers.openai_compat import EndpointSpec

    provider = NativeOpenAICompatibleProvider(
        EndpointSpec(name="local", base_url="http://127.0.0.1:8000/v1")
    )

It is an implementation of ``ILLMProvider`` of the extension itself: given to
an engine, it is called without the GIL, and the callbacks are awaited in the
task that awaits the provider, as the Python provider awaits them. A subclass
that overrides a port method (``complete_text`` ...) has that method called
instead, the others stay native; overriding ``build_body`` or ``estimate_spend``
has no effect on the native calls.

The connection and read timeouts come from the spec, retries are the turn's
(``LoopConstants``), TLS trusts the system roots plus ``HttpOptions.ca_file``,
the proxy and ``SSL_CERT_FILE``/``SSL_CERT_DIR`` are read from the environment
as ``httpx.AsyncClient()`` reads them (``HttpOptions.trust_env``). Unlike
``httpx``, the client holds a response to the body limits of ``HttpOptions``
(a whole body, a refusal's body, one event of a stream): past one the call is
an ``LLMProviderError`` and the rest of the body is not read.
"""
from __future__ import annotations

import json
from collections.abc import Mapping
from dataclasses import dataclass
from enum import Enum
from typing import Any

from protocore._rs import native as _ext
from protocore.contracts.llm import LLMRequest, LLMResponse

__all__ = ["HttpOptions", "NativeOpenAICompatibleProvider"]


@dataclass(frozen=True, slots=True)
class HttpOptions:
    """How the native HTTP client is built; the defaults reproduce ``httpx``."""

    #: A PEM bundle trusted besides the system roots.
    ca_file: str | None = None
    #: Negotiate HTTP/2 over TLS (``httpx`` does not by default).
    http2: bool = False
    #: An explicit proxy URL for every request (the environment's is then not read).
    proxy: str | None = None
    #: Read the proxy and the trust roots from the environment, as ``httpx`` does.
    trust_env: bool = True
    #: The most bytes of a whole response body read (a completion, a counting answer);
    #: past it the call is an ``LLMProviderError``. ``httpx`` has no such limit.
    max_response_bytes: int = 64 << 20
    #: The most bytes of the body of a refusal (HTTP 400 and up) read.
    max_error_body_bytes: int = 1 << 20
    #: The most bytes one event of a stream may hold before it ends (the unfinished
    #: line and its ``data`` lines so far).
    max_sse_event_bytes: int = 16 << 20
    #: How long the body of a stream is still read after ``[DONE]`` for its
    #: connection to go back to the pool, in milliseconds.
    drain_after_done_ms: int = 5000


def _plain(value: Any) -> Any:
    if isinstance(value, Enum):
        return value.value
    if isinstance(value, Mapping):
        return {str(k): _plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple, set, frozenset)):
        return [_plain(v) for v in value]
    if hasattr(value, "__dataclass_fields__"):
        return {name: _plain(getattr(value, name)) for name in value.__dataclass_fields__}
    return value


def _grammar_name(grammar: Any) -> str:
    name = type(grammar).__name__.lower()
    if "dsml" in name or getattr(grammar, "name", "") == "dsml":
        return "dsml"
    raise ValueError(f"the native provider does not know the text tool-call grammar {grammar!r}")


def _spec_document(endpoint: Any, http: HttpOptions) -> str:
    """The Python ``EndpointSpec`` as the JSON document the extension reads."""
    raw = _plain(endpoint)
    caps = raw.get("capabilities") or {}
    caps["text_tool_calls"] = [_grammar_name(g) for g in endpoint.capabilities.text_tool_calls]
    if endpoint.capabilities.images is not None:
        images = endpoint.capabilities.images
        caps["images"] = {
            "max_images": images.max_images,
            "max_bytes": images.max_bytes,
            "mime_types": None if images.mime_types is None else sorted(images.mime_types),
        }
    raw["capabilities"] = caps
    raw["headers"] = dict(endpoint.headers)
    raw["extra_body"] = dict(endpoint.extra_body)
    raw["http"] = {
        "ca_file": http.ca_file,
        "http2": http.http2,
        "proxy": http.proxy,
        "trust_env": http.trust_env,
        "max_response_bytes": http.max_response_bytes,
        "max_error_body_bytes": http.max_error_body_bytes,
        "max_sse_event_bytes": http.max_sse_event_bytes,
        "drain_after_done_ms": http.drain_after_done_ms,
    }
    return json.dumps(raw)


class NativeOpenAICompatibleProvider(_ext._OpenAICompat):
    """``ILLMProvider`` for chat-completions servers, over the native client."""

    def __new__(
        cls,
        endpoint: Any,
        *,
        image_loader: Any = None,
        on_usage: Any = None,
        on_failure: Any = None,
        admission: Any = None,
        pricing: Any = None,
        client: Any = None,
        http: HttpOptions | None = None,
    ) -> NativeOpenAICompatibleProvider:
        return super().__new__(
            cls,
            _spec_document(endpoint, http or HttpOptions()),
            image_loader=image_loader,
            on_usage=on_usage,
            on_failure=on_failure,
            admission=admission,
            pricing=pricing,
            client=client,
        )

    def __init__(
        self,
        endpoint: Any,
        *,
        image_loader: Any = None,
        on_usage: Any = None,
        on_failure: Any = None,
        admission: Any = None,
        pricing: Any = None,
        client: Any = None,
        http: HttpOptions | None = None,
    ) -> None:
        self.endpoint = endpoint
        self.client = client

    async def complete_text(self, request: LLMRequest) -> LLMResponse:
        return await super().complete_text(request)

    async def complete_structured(self, request: LLMRequest, response_schema: dict[str, Any]) -> LLMResponse:
        return await super().complete_structured(request, response_schema)

    async def count_request_tokens(self, request: LLMRequest) -> int | None:
        return await super().count_request_tokens(request)

    async def aclose(self) -> None:
        return None

    async def __aenter__(self) -> NativeOpenAICompatibleProvider:
        return self

    async def __aexit__(self, *exc: object) -> None:
        await self.aclose()
