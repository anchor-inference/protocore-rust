# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The OpenAI-compatible provider that runs its HTTP client in the native runtime.

``NativeOpenAICompatibleProvider`` is chosen explicitly; nothing replaces
``protocore.providers.openai_compat`` behind the caller's back, because that
provider has extension points (``client=``, subclasses overriding
``build_body``) a native one does not. It takes the same ``EndpointSpec`` and
gives the same ``LLMResponse``, ``ProviderDelta`` and errors, so a turn can
switch between the two by changing one line:

.. code-block:: python

    from protocore.native.openai import NativeOpenAICompatibleProvider
    from protocore.providers.openai_compat import EndpointSpec

    provider = NativeOpenAICompatibleProvider(
        EndpointSpec(name="local", base_url="http://127.0.0.1:8000/v1")
    )

The connection and read timeouts come from the spec, retries are the turn's
(``LoopConstants``), TLS trusts the system roots plus ``HttpOptions.ca_file``.
The requests are sent from the runtime of the extension: awaiting a call never
blocks the event loop, and cancelling it closes the connection.

Not taken by this class: ``image_loader``, ``on_usage``, ``on_failure``,
``admission`` and ``pricing`` (the callbacks of the Python adapter) and
``client=``. Giving one raises ``ValueError``; use the Python provider for
those.
"""
from __future__ import annotations

import json
from collections.abc import AsyncGenerator, Mapping
from dataclasses import dataclass
from enum import Enum
from typing import Any

from protocore._rs import native as _ext
from protocore.contracts.llm import LLMRequest, LLMResponse, ProviderDelta

__all__ = ["HttpOptions", "NativeOpenAICompatibleProvider"]


@dataclass(frozen=True, slots=True)
class HttpOptions:
    """How the native HTTP client is built; the defaults reproduce ``httpx``."""

    #: A PEM bundle trusted besides the system roots.
    ca_file: str | None = None
    #: Negotiate HTTP/2 over TLS (``httpx`` does not by default).
    http2: bool = False
    #: An explicit proxy URL for every request.
    proxy: str | None = None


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
    raw["http"] = {"ca_file": http.ca_file, "http2": http.http2, "proxy": http.proxy}
    return json.dumps(raw)


class NativeOpenAICompatibleProvider:
    """``ILLMProvider`` for chat-completions servers, over the native client."""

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
        given = {
            "image_loader": image_loader,
            "on_usage": on_usage,
            "on_failure": on_failure,
            "admission": admission,
            "pricing": pricing,
            "client": client,
        }
        for name, value in given.items():
            if value is not None:
                raise ValueError(f"the native provider does not take {name}; use the Python provider for it")
        self.endpoint = endpoint
        self._rs = _ext._OpenAICompat(_spec_document(endpoint, http or HttpOptions()))

    async def stream_with_tools(self, request: LLMRequest) -> AsyncGenerator[ProviderDelta, None]:
        stream = self._rs.stream(request)
        try:
            async for delta in stream:
                yield delta
        finally:
            await stream.aclose()

    async def complete_text(self, request: LLMRequest) -> LLMResponse:
        return await self._rs.complete_text(request)

    async def complete_structured(self, request: LLMRequest, response_schema: dict[str, Any]) -> LLMResponse:
        return await self._rs.complete_structured(request, response_schema)

    async def count_request_tokens(self, request: LLMRequest) -> int | None:
        return await self._rs.count_request_tokens(request)

    async def build_body(self, request: LLMRequest, *, stream: bool = False) -> dict[str, Any]:
        return await self._rs.build_body(request, stream)

    def request_headers(self, request: LLMRequest | None = None) -> dict[str, str]:
        return self._rs.request_headers(request)

    async def aclose(self) -> None:
        return None

    async def __aenter__(self) -> NativeOpenAICompatibleProvider:
        return self

    async def __aexit__(self, *exc: object) -> None:
        await self.aclose()
