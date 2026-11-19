# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A usage report at the edges of the integer ranges, from a small reply.

The reference counts usage in Python integers. The native provider counts
in ``i64``: a count within ``2**53 - 1`` (I-JSON) is read as the reference
reads it, and one past it is the provider's ``LLMProviderError`` (the error
a reply it cannot read is), never a panic of the sum after it. The corpus
puts each usage field, alone and beside a large neighbour, at ``-1``,
``2**53 - 1``, ``2**53``, ``2**63 - 1``, ``2**63``, ``2**64``, ``10**30``,
``1e300`` and a numeric string of 40 digits, in a JSON reply and in a stream.
"""
from __future__ import annotations

import json
from typing import Any

import pytest

pytest.importorskip("httpx")
from protocore.contracts.llm import LLMProviderError  # noqa: E402
from protocore.native.openai import NativeOpenAICompatibleProvider  # noqa: E402

from test_native_provider_server import REQUEST, Server  # noqa: E402

LIMIT = 2**53 - 1

#: Where a count can be, as a function of the value.
FIELDS: dict[str, Any] = {
    "prompt_tokens": lambda v: {"prompt_tokens": v, "completion_tokens": 3},
    "completion_tokens": lambda v: {"prompt_tokens": 3, "completion_tokens": v},
    "both": lambda v: {"prompt_tokens": v, "completion_tokens": v},
    "total_tokens": lambda v: {"prompt_tokens": 3, "completion_tokens": 3, "total_tokens": v},
    "cached_tokens": lambda v: {"prompt_tokens": 3, "prompt_tokens_details": {"cached_tokens": v}},
    "prompt_cache_hit_tokens": lambda v: {"prompt_tokens": 3, "prompt_cache_hit_tokens": v},
    "reasoning_tokens": lambda v: {"prompt_tokens": 3, "completion_tokens_details": {"reasoning_tokens": v}},
    "cache_creation_input_tokens": lambda v: {"prompt_tokens": 3, "cache_creation_input_tokens": v},
    "input_tokens": lambda v: {"input_tokens": v, "output_tokens": v},
}

#: The value as the JSON body carries it, and whether the engine reads it.
VALUES: dict[str, tuple[str, bool]] = {
    "-1": ("-1", True),
    "2**53-1": (str(LIMIT), True),
    "2**53": (str(2**53), False),
    "2**63-1": (str(2**63 - 1), False),
    "2**63": (str(2**63), False),
    "2**64": (str(2**64), False),
    "10**30": (str(10**30), False),
    "1e300": ("1e300", False),
    "digits": ('"' + "9" * 40 + '"', False),
}


def _usage(field: str, literal: str) -> str:
    marker = "__VALUE__"
    return json.dumps(FIELDS[field](marker)).replace(f'"{marker}"', literal)


async def _complete(usage: str, stream: bool) -> BaseException | None:
    if stream:
        events = [
            '{"choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":"stop"}]}',
            '{"choices":[],"usage":' + usage + "}",
        ]
        reply: Any = ("sse", events)
    else:
        body = '{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"usage":' + usage + "}"
        reply = ("json", 200, body)
    server = Server([reply])
    await server.start()
    provider = NativeOpenAICompatibleProvider(server.spec())
    try:
        if stream:
            async for _ in provider.stream_with_tools(REQUEST):
                pass
        else:
            await provider.complete_text(REQUEST)
    except BaseException as exc:  # noqa: BLE001 - a panic is a BaseException
        return exc
    finally:
        await provider.aclose()
        server.server.close()
    return None


@pytest.mark.parametrize("stream", [False, True], ids=["json", "stream"])
@pytest.mark.parametrize("field", list(FIELDS))
async def test_a_usage_count_is_read_or_refused_by_the_provider(field: str, stream: bool) -> None:
    outcomes = {}
    for name, (literal, read) in VALUES.items():
        error = await _complete(_usage(field, literal), stream)
        if read:
            outcomes[name] = "read" if error is None else f"{type(error).__name__}: {error}"
        else:
            outcomes[name] = (
                "refused"
                if isinstance(error, LLMProviderError) and f"past {LIMIT}" in str(error)
                else f"{type(error).__name__}: {error}"
            )
    expected = {name: "read" if read else "refused" for name, (_, read) in VALUES.items()}
    assert outcomes == expected
