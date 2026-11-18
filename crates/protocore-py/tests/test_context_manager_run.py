# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Session compaction's ``_Run`` against the pin's own.

A run of the facade and a run of the pin are built from the same fields and
asked the same things over the same in-memory summariser: the dataclass
surface, ``text``, ``report``, ``request``, ``call`` (with a section retry),
``summarise`` over one part and over several, and a request that keeps
failing. Answers, the requests the model saw, the progress reported and the
counters left on the object must be the same.
"""
from __future__ import annotations

import asyncio
import dataclasses

import pytest

import protocore.runtime.context.session_compaction as sc
from protocore._rs import unbuilt_names
from protocore.contracts.llm import LLMRequest, LLMProviderError
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.tests_support.adapters import InMemoryLLMProvider

from test_ctx_values import _load


@pytest.fixture(scope="module")
def pin():
    return _load("runtime/context/session_compaction.py")


class _Model(InMemoryLLMProvider):
    """Answers from a script; remembers what it was asked."""

    def __init__(self, replies: list[str | Exception]) -> None:
        super().__init__()
        self.replies = list(replies)
        self.asked: list[str] = []

    async def complete_text(self, request: LLMRequest):
        self.asked.append(request.messages[-1].text)
        reply = self.replies.pop(0) if self.replies else "## Progress\nok"
        if isinstance(reply, Exception):
            raise reply
        self.queue_response(text=reply)
        return await super().complete_text(request)


def _run(module, *, model_events: list, sleeps: list, settings=None, prompts=None, cancel=None):
    async def progress(update) -> None:
        model_events.append((update.stage, update.parts_total, update.parts_done))

    async def sleep(seconds: float) -> None:
        sleeps.append(seconds)

    return module._Run(
        settings=settings or sc.SessionCompactionSettings(),
        prompts=prompts or sc.SummaryPrompts(),
        language="English",
        focus="",
        observability=None,
        progress=progress,
        cancel=cancel,
        sleep=sleep,
    )


def _summariser(model):
    return sc.Summariser(provider=model, model="m", label="main")


def test_run_is_built_and_is_the_pins_dataclass(pin) -> None:
    assert "protocore.runtime.context.session_compaction._Run" not in set(unbuilt_names())
    ours = _run(sc, model_events=[], sleeps=[])
    assert [f.name for f in dataclasses.fields(ours)] == [f.name for f in dataclasses.fields(pin._Run)]
    assert (ours.parts, ours.merge_rounds, ours.section_problem, ours.done) == (0, 0, "", 0)
    ours.parts = 5
    assert ours.parts == 5
    ours.extra = "x"
    assert ours.extra == "x"
    same = dataclasses.replace(ours)
    assert same == ours and same is not ours
    assert repr(ours).startswith("_Run(settings=")
    with pytest.raises(TypeError):
        hash(ours)
    with pytest.raises(TypeError):
        sc._Run()

    class Sub(sc._Run):
        pass

    assert Sub(**{f.name: getattr(ours, f.name) for f in dataclasses.fields(ours)}).parts == 5


def test_text_answers_as_the_pin(pin) -> None:
    ours = _run(sc, model_events=[], sleeps=[])
    theirs = _run(pin, model_events=[], sleeps=[])
    for template, fields in (("{language}: {sections}", {}), ("{max_words} {missing} {{x}}", {"max_words": 3}),
                             ("{language}", {"language": "Deutsch"}), ("{0}", {}), ("{a!r}", {"a": 1})):
        try:
            want = theirs.text(template, **fields)
        except Exception as error:  # noqa: BLE001
            with pytest.raises(type(error)):
                ours.text(template, **fields)
            continue
        assert ours.text(template, **fields) == want


async def _both(pin, act, *, replies, settings=None):
    out = []
    for module in (sc, pin):
        events: list = []
        sleeps: list = []
        model = _Model(list(replies))
        run = _run(module, model_events=events, sleeps=sleeps, settings=settings)
        try:
            value = await act(run, _summariser(model))
            if hasattr(value, "message"):
                value = value.message.text
        except Exception as error:  # noqa: BLE001
            value = (type(error).__name__, str(error))
        out.append((value, model.asked, events, sleeps,
                    (run.parts, run.merge_rounds, run.section_problem, run.done)))
    return out


@pytest.mark.asyncio
async def test_methods_answer_as_the_pin(pin) -> None:
    update = sc.CompactionProgress("summarising", 2, 1, "main")
    request = LLMRequest(model="m", messages=[Message(role=MessageRole.user, content_blocks=[TextBlock(text="q")])])
    small = sc.SummaryInput(previous="", transcript="[USER] hello\n[ASSISTANT] hi")
    big = sc.SummaryInput(previous="earlier summary", transcript="\n".join(f"[USER] line {i} " + "x" * 200
                                                                            for i in range(400)))
    settings = sc.SessionCompactionSettings(chunk_tokens=2_000, retry_pauses=(0.5, 1.0))
    cases = [
        (lambda run, s: run.report(update), ["x"], None),
        (lambda run, s: run.request(s, request), ["answer"], None),
        (lambda run, s: run.request(s, request),
         [LLMProviderError("down", retryable=True), LLMProviderError("down", retryable=True), "late"], settings),
        (lambda run, s: run.request(s, request), [LLMProviderError("down", retryable=True)] * 4, settings),
        (lambda run, s: run.call(s, "prompt", "body", words=50, strict=False), ["plain"], None),
        (lambda run, s: run.call(s, "prompt", "body", words=50, strict=True), ["no headings", "still none"], None),
        (lambda run, s: run.call(s, "prompt", "body", words=50, strict=False), ["   "], None),
        (lambda run, s: run.summarise(s, small, 120), [], None),
        (lambda run, s: run.summarise(s, big, 300), [], settings),
    ]
    for act, replies, given in cases:
        ours, theirs = await _both(pin, act, replies=replies, settings=given)
        assert ours == theirs


@pytest.mark.asyncio
async def test_a_set_cancel_event_stops_a_request_as_on_the_pin(pin) -> None:
    request = LLMRequest(model="m", messages=[Message(role=MessageRole.user, content_blocks=[TextBlock(text="q")])])
    outcomes = []
    for module in (sc, pin):
        cancel = asyncio.Event()
        cancel.set()
        run = _run(module, model_events=[], sleeps=[], cancel=cancel)
        with pytest.raises(Exception) as raised:
            await run.request(_summariser(_Model(["x"])), request)
        outcomes.append((type(raised.value).__name__, str(raised.value)))
    assert outcomes[0] == outcomes[1]
