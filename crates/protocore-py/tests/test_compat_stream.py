# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Async iterators of the host as port streams.

No prefetch: the host's iterator advances only when the turn asks for the
next item. A cancelled ``__anext__`` finishes - its ``except``/``finally``
run - before the turn's ``aclose()`` reaches the iterator. And
``stream_with_tools`` takes either an async iterator or a coroutine that
returns one, the first item deciding the kind of the stream
(``runtime/query.py:13639-13665`` at the pin).
"""
from __future__ import annotations

import asyncio
import logging
import types
from typing import Any

import pytest
from pydantic import BaseModel, ConfigDict

import protocore.contracts.llm as llm_contracts
from protocore._rs import native as ext
from protocore.native import run_generator

_TestEngine = getattr(ext, "_TestEngine", None)
pytestmark = pytest.mark.skipif(_TestEngine is None, reason="needs a wheel built with rt-testing")


class Anything:
    pass


def engine(**slots):
    base = {k: Anything() for k in ("llm", "tools", "events", "hooks", "skills", "blobs")}
    base.update(slots)
    return _TestEngine(**base)


def run(e, script):
    return run_generator(None, types.SimpleNamespace(open=lambda: e.open_turn(list(script))))


async def collect(e, script):
    return [x async for x in run(e, script)]


# ----------------------------------------------------------- no prefetch

class Chunks:
    """`IBlobStore.get_stream`: a sync call returning an async generator."""

    def __init__(self, n):
        self.n = n
        self.log: list[str] = []

    def get_stream(self, tenant_id, ref):
        async def gen():
            try:
                for i in range(self.n):
                    self.log.append(f"yield {i}")
                    yield str(i).encode()
            finally:
                self.log.append("finally")

        self.log.append(f"get_stream {ref}")
        return gen()


async def test_the_host_iterator_advances_only_as_far_as_the_turn_reads():
    blobs = Chunks(10)
    turn = run(engine(blobs=blobs), [("blob_stream", "ref", 2)])
    assert await turn.__anext__() == b"0"
    assert blobs.log == ["get_stream ref", "yield 0"]
    assert await turn.__anext__() == b"1"
    assert blobs.log == ["get_stream ref", "yield 0", "yield 1"]
    assert await turn.__anext__() == "closed"
    assert blobs.log == ["get_stream ref", "yield 0", "yield 1", "finally"]
    with pytest.raises(StopAsyncIteration):
        await turn.__anext__()


async def test_a_stream_to_its_end():
    blobs = Chunks(3)
    assert await collect(engine(blobs=blobs), [("blob_stream", "r")]) == [b"0", b"1", b"2", "closed"]
    assert blobs.log[-1] == "finally"


# ------------------------------------------ aclose after a cancelled anext

class Stuck:
    """An async iterator whose `__anext__` waits until cancelled."""

    def __init__(self):
        self.log: list[str] = []
        self.waiting = asyncio.Event()

    def get_stream(self, tenant_id, ref):
        return self

    def __aiter__(self):
        return self

    async def __anext__(self):
        self.log.append("anext")
        self.waiting.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            self.log.append("anext cancelled")
            await asyncio.sleep(0)
            self.log.append("anext done")
            raise

    async def aclose(self):
        self.log.append("aclose")


async def test_aclose_reaches_the_iterator_after_its_cancelled_anext_is_done():
    blobs = Stuck()
    e = engine(blobs=blobs)

    async def consume():
        return await collect(e, [("blob_stream", "r")])

    task = asyncio.create_task(consume())
    await blobs.waiting.wait()
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    assert blobs.log == ["anext", "anext cancelled", "anext done", "aclose"]


# --------------------------------------------------- stream_with_tools

class _Request(BaseModel):
    model_config = ConfigDict(extra="allow")


class _Delta(BaseModel):
    """Stand-in for the pin's ProviderDelta until the types area builds it."""

    model_config = ConfigDict(extra="allow")
    kind: str
    content: str | None = None


class _Event(BaseModel):
    """Stand-in for the pin's LLMStreamEvent."""

    name: str
    payload: dict[str, Any] = {}


@pytest.fixture
def stream_models(monkeypatch):
    # The adapters read the facade's classes at each call.
    monkeypatch.setattr(llm_contracts, "LLMRequest", _Request)
    monkeypatch.setattr(llm_contracts, "ProviderDelta", _Delta)
    monkeypatch.setattr(llm_contracts, "LLMStreamEvent", _Event)


def delta(text):
    return _Delta(kind="text", content=text)


class GenProvider:
    def __init__(self, items):
        self.items = items
        self.requests = []

    def stream_with_tools(self, request):
        self.requests.append(request)

        async def gen():
            for item in self.items:
                yield item

        return gen()


class CoroProvider(GenProvider):
    async def stream_with_tools(self, request):  # a coroutine returning the iterator
        await asyncio.sleep(0)
        return GenProvider.stream_with_tools(self, request)


@pytest.mark.parametrize("provider_class", [GenProvider, CoroProvider])
async def test_stream_with_tools_takes_an_iterator_or_a_coroutine_returning_one(stream_models, provider_class):
    provider = provider_class([delta("a"), delta("b")])
    out = await collect(engine(llm=provider), [("llm_stream",)])
    assert [kind for kind, _ in out[:-1]] == ["delta", "delta"]
    assert [d["content"] for _, d in out[:-1]] == ["a", "b"]
    assert out[-1] == "closed"
    (request,) = provider.requests
    assert isinstance(request, _Request) and request.model == "stub-model"


async def test_the_first_item_decides_the_kind_and_the_other_kind_is_dropped(stream_models):
    provider = GenProvider([_Event(name="message_start"), delta("dropped"), _Event(name="message_stop")])
    out = await collect(engine(llm=provider), [("llm_stream",)])
    assert [(k, v["name"]) for k, v in out[:-1]] == [("event", "message_start"), ("event", "message_stop")]


async def test_an_unknown_first_item_ends_the_stream_with_the_references_warning(stream_models, caplog):
    provider = GenProvider([object(), delta("never")])
    with caplog.at_level(logging.WARNING, logger="protocore.runtime.query"):
        out = await collect(engine(llm=provider), [("llm_stream",)])
    assert out == ["closed"]
    assert any(r.name == "protocore.runtime.query" and "unknown LLM stream item type: object" in r.getMessage()
               for r in caplog.records)


async def test_an_unknown_later_item_is_skipped(stream_models):
    provider = GenProvider([delta("a"), object(), delta("b")])
    out = await collect(engine(llm=provider), [("llm_stream",)])
    assert [v["content"] for _, v in out[:-1]] == ["a", "b"]


async def test_the_provider_receives_the_request_as_the_contract_model():
    from protocore.contracts.llm import LLMRequest

    provider = GenProvider([])
    await collect(engine(llm=provider), [("llm_stream",)])
    assert len(provider.requests) == 1
    assert isinstance(provider.requests[0], LLMRequest)
