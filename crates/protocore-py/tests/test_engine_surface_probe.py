# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Runs of the engine asked of the pin and of the wheel alike.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> what the run gave (the
events, type and payload, then the engine's state). Collected by pytest it
asks nothing; ``test_engine_surface_turn.py`` runs it twice and compares.
"""
from __future__ import annotations

import sys

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

import asyncio  # noqa: E402
import json  # noqa: E402


def _engine(llm, **config):
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m",
            **{"rc": LoopConstants(model_context_window=4096), **config},
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _user(text: str):
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


async def _run(engine, message, *, stop_inside: bool = False, stop_on: str | None = None) -> list:
    out = []
    try:
        async for event in engine.run(message):
            out.append([str(event.type), event.payload,
                        engine._current_turn_task is asyncio.current_task()])
            if stop_inside or str(event.type) == stop_on:
                engine.stop()
    except Exception as exc:  # the answer is what it raised
        out.append(["raised", type(exc).__name__, str(exc)])
    out.append({"state": str(engine.state), "turn_count": engine.turn_count,
                "stop_requested": engine.stop_requested,
                "turn_task_after": engine._current_turn_task is None})
    return out


async def _cases() -> dict:
    from protocore.tests_support.adapters import InMemoryLLMProvider

    answers = {}
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    answers["text_turn"] = await _run(_engine(llm), _user("hello"))
    llm = InMemoryLLMProvider()
    llm.queue_response(text="hi there")
    answers["text_turn_stop_inside"] = await _run(_engine(llm), _user("hello"), stop_inside=True)
    answers["continuation_of_nothing"] = await _run(_engine(InMemoryLLMProvider()), None)
    llm = InMemoryLLMProvider()
    llm.queue_scripted_stream(_three_deltas())
    engine = _engine(llm)
    answers["stop_on_the_first_of_three_deltas"] = await _run(
        engine, _user("hello"), stop_on="content_block_delta"
    )
    answers["stop_on_the_first_of_three_deltas"].append(_history(engine))
    for case, raises in (("cache_observer_records", False), ("cache_observer_raises", True)):
        observer = _Observer(raises)
        llm = InMemoryLLMProvider()
        llm.queue_scripted_stream(_three_deltas(usage={
            "input_tokens": 400, "output_tokens": 7, "cache_read_input_tokens": 300}))
        engine = _engine(llm, cache_observer=observer)
        answers[case] = await _run(engine, _user("hello"))
        answers[case].append({"observations": observer.seen, "history": _history(engine)})
    answers["idle_after_the_first_delta"] = await _run(
        _engine(_Hangs(), rc=_idle_rc()), _user("hello")
    )
    answers["idle_without_retries_or_wind_down"] = await _run(
        _engine(_Hangs(), rc=_idle_rc(
            llm_transient_error_retry_max_attempts=0, soft_stop_enabled=False)),
        _user("hello"),
    )
    for case, verdict in (
        ("foreign_verdict", _ForeignVerdict("insufficient_quota", "yes", "2.5", True, True)),
        ("foreign_verdict_permanent_reason", _ForeignVerdict("billing", 1, True, None, 0)),
        ("foreign_verdict_known_reason", _ForeignVerdict("rate_limit", False, 3, None, 0)),
    ):
        answers[case] = await _run(
            _engine(_Raises(verdict), rc=_idle_rc(
                llm_transient_error_retry_max_attempts=0, soft_stop_enabled=False)),
            _user("hello"),
        )
    return answers


class _ForeignVerdict:
    """An adapter's own verdict type (a ``FailoverReason`` taxonomy), not the
    contract's ``ProviderFailure``."""

    def __init__(self, reason, retryable, retry_after, should_compress, should_fallback):
        self.reason = reason
        self.retryable = retryable
        self.retry_after_seconds = retry_after
        self.should_compress = should_compress
        self.should_fallback = should_fallback
        self.provider_message = "over capacity"


class _Raises:
    """A provider whose stream raises ``LLMProviderError`` carrying ``verdict``."""

    def __init__(self, verdict) -> None:
        self.verdict = verdict

    def __getattr__(self, name):
        from protocore.tests_support.adapters import InMemoryLLMProvider

        return getattr(InMemoryLLMProvider(), name)

    async def stream_with_tools(self, request):
        from protocore.contracts.llm import LLMProviderError

        error = LLMProviderError("upstream refused")
        error.classified = self.verdict
        raise error
        yield  # pragma: no cover


def _idle_rc(**rc):
    from protocore.contracts.runtime_constants import LoopConstants

    return LoopConstants(
        model_context_window=4096,
        llm_stream_idle_timeout_seconds=0.2,
        llm_stream_stall_threshold_seconds=0.05,
        **rc,
    )


class _Hangs:
    """A provider that streams one delta and then nothing, for ever."""

    def __getattr__(self, name):
        from protocore.tests_support.adapters import InMemoryLLMProvider

        return getattr(InMemoryLLMProvider(), name)

    async def stream_with_tools(self, request):
        from protocore.contracts.llm import LLMStreamEvent

        yield LLMStreamEvent(name="content_block_delta", payload={"kind": "text", "text": "a"})
        await asyncio.sleep(3600)


class _Observer:
    """A host ``CacheObserverProtocol`` that records, or raises, each call."""

    def __init__(self, raises: bool) -> None:
        self.raises = raises
        self.seen: list = []

    def record_run_cache_hit_rate(self, **kwargs) -> None:
        self.seen.append(kwargs)
        if self.raises:
            raise RuntimeError("observer down")


def _three_deltas(usage: dict | None = None) -> list:
    """A text block streamed as ``a``, ``b``, ``c``; a usage envelope after
    the deltas when one is given."""
    from protocore.contracts.llm import LLMStreamEvent

    script = [
        LLMStreamEvent(name="message_start", payload={}),
        LLMStreamEvent(name="content_block_start", payload={"kind": "text"}),
    ]
    script += [
        LLMStreamEvent(name="content_block_delta", payload={"kind": "text", "text": t})
        for t in "abc"
    ]
    if usage is not None:
        script.append(LLMStreamEvent(name="usage", payload=usage))
    script += [
        LLMStreamEvent(name="content_block_stop", payload={}),
        LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn"}),
    ]
    return script


def _history(engine) -> list:
    return [
        [m.role.value, "".join(getattr(b, "text", "") for b in m.content_blocks)]
        for m in engine.history
    ]


if __name__ == "__main__":
    print(json.dumps(asyncio.run(_cases()), sort_keys=True, default=str))
