# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A model takes a weak reference; a request's extras take any object."""
from __future__ import annotations

import gc
import weakref

from protocore.contracts.llm import LLMRequest
from protocore.contracts.types import Message, MessageRole, TextBlock


def test_a_message_takes_a_weak_reference():
    m = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    ref = weakref.ref(m)
    assert ref() is m
    block = TextBlock(text="x")
    assert weakref.ref(block)() is block
    del m
    gc.collect()
    assert ref() is None


def test_request_extras_hold_any_object():
    marker = object()
    request = LLMRequest(model="x", messages=[], extra={"k": marker, "n": 1, "nested": {"o": marker}})
    assert request.extra["k"] is marker
    assert request.extra["nested"]["o"] is marker
    assert request.extra["n"] == 1
    plain = LLMRequest(model="x", messages=[], extra={"n": 1})
    assert plain.extra == {"n": 1}
