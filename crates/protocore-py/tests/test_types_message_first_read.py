# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The first read of a mapping or a sequence field makes that field and no other.

A model's fields are Python objects only once something reads them. The first
read of ``metadata`` (or ``content_blocks``) of a message used to make every
field the message has - the moment, the blocks, the reasoning items - and keep
the ones nobody can change, so a host reading one key of the metadata of a
long history paid for fields it never looked at. Now the field read is made
alone, and a later read of another field makes that one. What a read gives,
and what ``__dict__``, a copy, a dump and an equality see afterwards, is the
same whatever the order of the reads.
"""
from __future__ import annotations

import copy
import gc
import statistics
import sys
from collections.abc import Callable

import pytest

from protocore.contracts.types import Message, MessageRole, TextBlock, ToolUseBlock

COUNT = 2000


def _messages(count: int = COUNT) -> list[Message]:
    return [
        Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"m{i}")], metadata={"k": i, "n": {"a": [1, 2]}})
        for i in range(count)
    ]


def _blocks_made_by(read: Callable[[Message], object]) -> float:
    messages = _messages()
    gc.collect()
    gc.disable()
    try:
        before = sys.getallocatedblocks()
        for message in messages:
            read(message)
        after = sys.getallocatedblocks()
    finally:
        gc.enable()
    return (after - before) / COUNT


def _median_blocks(read: Callable[[Message], object]) -> float:
    return statistics.median(_blocks_made_by(read) for _ in range(3))


def _read_everything(message: Message) -> None:
    for name in ("role", "content_blocks", "reasoning_content", "reasoning_items", "metadata", "created_at"):
        getattr(message, name)


#: What reading one field has to save over reading them all, in memory blocks per
#: message. The size of a dictionary and of the blocks the interpreter takes for it
#: differ from one version of CPython to the next (about 2 and 3 blocks per message
#: to read everything), so a read is measured against the read of every field in the
#: same run, never against a number: the single field has to cost at least this much
#: less. A message that made every field on the first read costs the same.
SAVED_PER_MESSAGE = 0.5


def test_reading_the_metadata_of_a_message_makes_nothing_but_the_metadata() -> None:
    # The instance dictionary and its table; the moment, the enumeration
    # member and the empty reasoning fields are not made with it.
    _median_blocks(_read_everything)  # the interpreter's caches, warm
    everything = _median_blocks(_read_everything)
    assert _median_blocks(lambda message: message.metadata) + SAVED_PER_MESSAGE < everything


def test_reading_the_blocks_of_a_message_makes_nothing_but_the_blocks() -> None:
    _median_blocks(_read_everything)
    everything = _median_blocks(_read_everything)
    assert _median_blocks(lambda message: message.content_blocks) + SAVED_PER_MESSAGE < everything


@pytest.mark.parametrize("order", [
    ("metadata", "role", "created_at", "content_blocks", "reasoning_content", "reasoning_items"),
    ("content_blocks", "metadata", "reasoning_items", "role", "created_at", "reasoning_content"),
    ("role", "metadata", "created_at"),
    ("created_at", "reasoning_items", "metadata"),
])
def test_every_field_reads_the_same_whatever_was_read_first(order: tuple[str, ...]) -> None:
    fresh = _messages(3)[0]
    other = _messages(3)[0]
    for name in order:
        getattr(fresh, name)
    for name in ("role", "content_blocks", "reasoning_content", "reasoning_items", "metadata"):
        assert getattr(fresh, name) == getattr(other, name)
    assert fresh.role is MessageRole.user
    assert fresh.metadata == {"k": 0, "n": {"a": [1, 2]}}
    assert fresh.reasoning_items is None and fresh.reasoning_content is None
    assert fresh.created_at.tzinfo is not None
    assert fresh == other.model_copy(update={"created_at": fresh.created_at})
    assert set(vars(fresh)) == {"role", "content_blocks", "reasoning_content", "reasoning_items", "created_at", "metadata"}


def test_a_message_read_by_one_field_dumps_copies_and_compares_whole() -> None:
    message = Message(role=MessageRole.assistant, content_blocks=[ToolUseBlock(tool_call_id="c", name="Read", arguments_json="{}")],
                      metadata={"k": 1}, reasoning_content="why")
    message.metadata["k"] = 2
    dumped = message.model_dump(mode="json")
    assert dumped["metadata"] == {"k": 2}
    assert dumped["reasoning_content"] == "why"
    assert dumped["role"] == "assistant"
    clone = copy.deepcopy(message)
    assert clone.metadata == {"k": 2} and clone.metadata is not message.metadata
    assert clone.reasoning_content == "why"
    assert message.model_copy().metadata == {"k": 2}
    assert Message.model_validate(dumped).metadata == {"k": 2}
