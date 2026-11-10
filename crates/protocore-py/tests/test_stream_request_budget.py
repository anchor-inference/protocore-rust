# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The request budget's host surface on the wheel, against the pin's own.

The pin's ``runtime/request_budget.py`` is loaded from the pinned checkout
under a private name (see ``test_stream_resilience.py``) and given the same
requests, providers and caches: fits, counts, digests, anchors, backoff and
log records must match.
"""
from __future__ import annotations

import asyncio
import logging
from typing import Any

import pytest

import protocore.runtime.request_budget as native
from protocore.contracts.llm import LLMContextWindowExceeded, LLMRequest
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock

from test_stream_resilience import _load

pinned = _load("runtime/request_budget.py")


def _msg(text: str, role: MessageRole = MessageRole.user) -> Message:
    return Message(role=role, content_blocks=[TextBlock(text=text)])


class _Counter:
    def __init__(self, answers: list[Any]) -> None:
        self.answers = list(answers)
        self.counted = 0

    async def count_request_tokens(self, request: LLMRequest) -> Any:
        self.counted += 1
        answer = self.answers.pop(0)
        if isinstance(answer, BaseException):
            raise answer
        return answer


def _rc(**kw: Any) -> LoopConstants:
    return LoopConstants(**{"model_context_window": 8_192, "request_context_safety_tokens": 0, **kw})


async def _scenario(module: Any, answers: list[Any], rc: LoopConstants) -> list[Any]:
    provider = _Counter(answers)
    cache = module.ExactTokenCountCache()
    out: list[Any] = []
    parts = ["x" * 20_000]
    for step in range(len(answers) + 1):
        request = LLMRequest(
            model="m",
            messages=[_msg(p) for p in parts],
            max_tokens=1_000,
            extra={"cache_breakpoints": [step]},
        )
        seen: list[int] = []
        try:
            fitted = await module.fit_request_to_context_measured(
                request, rc, provider, cache=cache, on_measured=seen.append
            )
            out.append((fitted.request.max_tokens, fitted.raw_estimate, fitted.estimate, fitted.measured, fitted.request is request))
        except LLMContextWindowExceeded as exc:
            out.append(("exceeded", str(exc), type(exc.__cause__).__name__))
        out.append((seen, provider.counted, len(cache), cache.backoff_until > 0))
        anchor = cache.anchor
        out.append(None if anchor is None else (anchor.model, anchor.measured, sorted(anchor.message_digests), anchor.frame_digest))
        parts.append("y" * 50 * (step + 1))
        cache.backoff_until = 0.0
    return out


@pytest.mark.parametrize(
    "answers",
    [
        [7_800, 7_800, 7_800],
        [RuntimeError("down"), 7_000, None],
        [True, 0, 50_000],
        [7_900, 7_900],
    ],
    ids=["counts", "failure", "unusable", "fills"],
)
def test_measured_fit_matches_the_pin(answers: list[Any], caplog: pytest.LogCaptureFixture) -> None:
    results = []
    for module in (pinned, native):
        caplog.clear()
        with caplog.at_level(logging.WARNING):
            got = asyncio.run(_scenario(module, list(answers), _rc()))
        got.append([(r.levelname, r.getMessage()) for r in caplog.records])
        results.append(got)
    assert results[1] == results[0]


def test_digests_and_estimates_match_the_pin() -> None:
    rc = _rc(token_estimate_calibration=1.7)
    request = LLMRequest(
        model="m",
        messages=[_msg("sys", MessageRole.system), _msg("héllo " * 300)],
        max_tokens=500,
        temperature=0.3,
        extra={"forced_tool_choice": "x", "keep": 1},
    )
    for name in (
        "estimate_request_prompt_tokens_uncalibrated",
        "estimate_request_overhead_tokens_uncalibrated",
        "estimate_request_prompt_tokens",
    ):
        assert getattr(native, name)(request, rc) == getattr(pinned, name)(request, rc), name
    assert native.request_content_key(request) == pinned.request_content_key(request)
    assert native.request_digests(request).messages == pinned.request_digests(request).messages
    assert native.message_digest(request.messages[1]) == pinned.message_digest(request.messages[1])
    assert native.fit_request_to_context(request, rc).max_tokens == pinned.fit_request_to_context(request, rc).max_tokens
    with pytest.raises(LLMContextWindowExceeded) as a:
        native.fit_max_tokens(prompt_tokens=10, requested_max_tokens=1, context_window=10)
    with pytest.raises(LLMContextWindowExceeded) as b:
        pinned.fit_max_tokens(prompt_tokens=10, requested_max_tokens=1, context_window=10)
    assert str(a.value) == str(b.value)


def test_cache_keeps_the_newest_entries() -> None:
    for module in (pinned, native):
        cache = module.ExactTokenCountCache()
        for key in "abcd":
            cache.put(key, ord(key), max_entries=2)
        assert cache.get("a") is None and cache.get("c") == ord("c")
        cache.put("e", 1, max_entries=2)
        assert len(cache) == 2 and cache.get("c") == ord("c") and cache.get("d") is None
        with pytest.raises(AttributeError):
            cache.other = 1  # type: ignore[attr-defined]
