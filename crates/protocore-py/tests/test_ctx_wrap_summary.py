# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``compaction._wrap_compaction_summary`` and ``_stable_turn_key`` against the pin's own, on the same inputs."""
from __future__ import annotations

import pytest

import protocore.runtime.context.compaction as compaction
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolResultBlock, ToolUseBlock

from test_ctx_values import _load

KEYS = ["", "k0", "a1b2c3d4e5f6a7b8", "id with 'quote'", "ключ"]
TEXTS = ["", "## Progress\nDid a thing.", "line\n" * 50, "<compacted-turn id='x'>nested</compacted-turn>", "Привет"]
ATTRIBUTES = ["", "messages='3' kind='session'", " lead", "kind='floor'"]


def test_wrap_answers_as_the_pin() -> None:
    pin = _load("runtime/context/compaction.py")
    for key in KEYS:
        for text in TEXTS:
            assert compaction._wrap_compaction_summary(key, text) == pin._wrap_compaction_summary(key, text)
            for attributes in ATTRIBUTES:
                got = compaction._wrap_compaction_summary(key, text, attributes=attributes)
                want = pin._wrap_compaction_summary(key, text, attributes=attributes)
                assert got == want, (key, text[:20], attributes)


def test_attributes_are_keyword_only() -> None:
    with pytest.raises(TypeError):
        compaction._wrap_compaction_summary("k", "t", "a")  # type: ignore[misc]


def _messages() -> list[Message]:
    return [
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="the task")]),
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="the task")], metadata={"x": 1}),
        Message(role=MessageRole.assistant, content_blocks=[
            TextBlock(text="calling"),
            ToolUseBlock(tool_call_id="c1", name="Read", arguments_json='{"path": "a.py"}'),
        ]),
        Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id="c1", content="body " * 40)]),
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="Привет мир")]),
        Message(role=MessageRole.assistant, content_blocks=[]),
    ]


def test_stable_turn_key_answers_as_the_pin() -> None:
    pin = _load("runtime/context/compaction.py")
    for message in _messages():
        assert compaction._stable_turn_key(message) == pin._stable_turn_key(message)
