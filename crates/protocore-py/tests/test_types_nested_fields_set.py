# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A model read out of a field of another says what was supplied for it, as the pin does.

``Message.model_validate({"role": "user", "content_blocks": [{"kind":
"tool_result", "tool_call_id": "c", "content": "x"}]}).content_blocks[0]
.model_fields_set`` is ``{"kind", "tool_call_id", "content"}``: what the caller
wrote for the block, not the fields the Rust value writes for it
(``canonical_ref``, ``canonical_content``, ``path``, ``is_error``, ...).
``test_types_nested_fields_set_probe.py`` asks the pinned checkout, on the
reference interpreter, and the wheel the same questions of every model of the
package that holds another model (the blocks of a message, the images of a
result, the records of a ledger, ...) after each way an outer model is made,
and of every kind of block given as a dictionary.
"""
from __future__ import annotations

import json
from pathlib import Path

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_nested_fields_set_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probe_sees_what_was_supplied(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["block tool result: message"]["value"][".content_blocks[0]"] == ["content", "kind", "tool_call_id"]
    assert pin["block tool result without kind: message"]["value"][".content_blocks[0]"] == ["content", "tool_call_id"]
    assert pin["block tool result with images: message"]["value"][".content_blocks[0].images[0]"] == ["blob_ref"]
    assert pin["block tool result: block dump unset"]["value"] == {"content": "x", "kind": "tool_result", "tool_call_id": "c"}
    assert pin["contracts.llm.LLMRequest: validate dict"]["value"][".messages[0].content_blocks[0]"] == ["text"]


def test_a_nested_block_is_what_its_caller_wrote() -> None:
    from protocore.contracts.types import Message, ToolResultBlock

    message = Message.model_validate({
        "role": "user",
        "content_blocks": [{"kind": "tool_result", "tool_call_id": "c", "content": "x"}],
    })
    block = message.content_blocks[0]
    assert isinstance(block, ToolResultBlock)
    assert block.model_fields_set == {"kind", "tool_call_id", "content"}
    assert block.model_dump(exclude_unset=True, mode="json") == {"kind": "tool_result", "tool_call_id": "c", "content": "x"}
    assert message.content_blocks[0] is block


def test_a_block_the_caller_handed_over_keeps_its_own_record() -> None:
    from protocore.contracts.types import Message, TextBlock

    block = TextBlock(text="x", kind="text")
    message = Message(role="user", content_blocks=[block])
    assert message.content_blocks[0] is block
    assert block.model_fields_set == {"text", "kind"}
