# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The in-memory adapters' state as the reference's tests reach for it.

``InMemoryHookManager.invocations`` is a list attribute on the reference: one
object, which a replaced ``invoke`` appends to; so is the LLM provider's
``_calls``, which ``calls`` reads. The adapters' private state
(``_queue``, ``_store``, ``_streams``, ...) is the pin's: the package ships
``protocore.tests_support`` as the pin's Python, so what a host writes into
that state is what the adapter itself reads.
"""
from __future__ import annotations

import asyncio
from collections import deque

import pytest

from protocore.contracts.types import BlobMetadata, Event, HookEvent
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
)


async def test_invocations_is_one_list_that_keeps_what_a_host_appends() -> None:
    hooks = InMemoryHookManager()
    listed = hooks.invocations
    assert listed == []
    assert hooks.invocations is listed
    hooks.invocations.append(("recorded", {}, "t"))
    await hooks.invoke(event=HookEvent.pre_tool_use, payload={"a": 1}, tenant_id="t")
    assert hooks.invocations is listed
    assert len(listed) == 2
    assert listed[0] == ("recorded", {}, "t")
    assert listed[1][0] == HookEvent.pre_tool_use
    assert listed[1][1] == {"a": 1}


async def test_invocations_can_be_replaced_like_an_attribute() -> None:
    hooks = InMemoryHookManager()
    await hooks.invoke(event=HookEvent.pre_tool_use, payload={}, tenant_id="t")
    fresh: list = []
    hooks.invocations = fresh
    assert hooks.invocations is fresh
    assert fresh == []


async def test_calls_reads_the_list_a_subclass_appends_to() -> None:
    class _Recording(InMemoryLLMProvider):
        async def stream_with_tools(self, request):  # type: ignore[override]
            self._calls.append(request)
            yield {"type": "message_stop", "stop_reason": "end_turn"}

    llm = _Recording()
    assert llm._calls is llm._calls
    async for _event in llm.stream_with_tools("a request"):
        pass
    assert llm.calls == ("a request",)


@pytest.mark.parametrize(
    ("factory", "name", "kind"),
    [
        (InMemoryLLMProvider, "_queue", deque),
        (InMemoryBlobStore, "_lock", asyncio.Lock),
        (InMemoryEventStream, "_new_event", dict),
        (InMemoryHookManager, "_specs", dict),
    ],
)
def test_the_references_private_state_is_the_pins(factory, name: str, kind: type) -> None:
    adapter = factory()
    assert isinstance(getattr(adapter, name), kind)
    assert name in vars(adapter)


async def test_the_blob_store_reads_what_a_host_puts_into_its_store() -> None:
    store = InMemoryBlobStore()
    md = await store.put("t", b"masked text", content_type="text/plain")
    view = store._store
    assert list(view) == [("t", md.ref)]
    content, held = view[("t", md.ref)]
    assert content == b"masked text"
    assert held == md
    other = BlobMetadata(ref="t/other", tenant_id="t", content_type="text/plain", size_bytes=1, sha256="0")
    view[("t", "t/other")] = (b"x", other)
    assert await store.get("t", "t/other") == b"x"
    assert await store.exists("t", "t/other")


async def test_the_event_stream_reads_what_a_host_puts_into_its_streams() -> None:
    stream = InMemoryEventStream()
    for run in ("r2", "r1", "r2"):
        await stream.emit(Event(name="x", run_id=run, payload={"tenant_id": "t"}))
    view = stream._streams
    assert list(view) == [("t", "r2"), ("t", "r1")]
    assert [e.run_id for e in view[("t", "r2")]] == ["r2", "r2"]
    view[("t", "r3")] = [Event(name="y", run_id="r3")]
    assert [e.name for e in stream.stream_for("t", "r3")] == ["y"]


def test_another_missing_name_is_an_attribute_error() -> None:
    assert not hasattr(InMemoryLLMProvider(), "_not_the_references")
    assert getattr(InMemoryBlobStore(), "_nothing", None) is None
