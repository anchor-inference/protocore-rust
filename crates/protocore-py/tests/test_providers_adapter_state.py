# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The in-memory adapters' state as the reference's tests reach for it.

``InMemoryHookManager.invocations`` is a list attribute on the reference: one
object, which a replaced ``invoke`` appends to; so is the LLM provider's
``_calls``, which ``calls`` reads. The adapters' private state
(``_queue``, ``_store``, ``_streams``, ...) is native here; reading it is a
loud ``UnbuiltError``, not the ``AttributeError`` a provider would turn into a
failed run.
"""
from __future__ import annotations

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.types import HookEvent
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
    ("factory", "name"),
    [
        (InMemoryLLMProvider, "_queue"),
        (InMemoryBlobStore, "_store"),
        (InMemoryEventStream, "_streams"),
        (InMemoryHookManager, "_specs"),
    ],
)
def test_the_references_private_state_is_unbuilt(factory, name: str) -> None:
    with pytest.raises(UnbuiltError, match=rf"{factory.__name__}\.{name} is not built yet"):
        getattr(factory(), name)


def test_another_missing_name_is_an_attribute_error() -> None:
    assert not hasattr(InMemoryLLMProvider(), "_not_the_references")
    assert getattr(InMemoryBlobStore(), "_nothing", None) is None
