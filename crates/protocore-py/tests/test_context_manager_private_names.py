# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The private helpers of session memory, and the manager's logger, against
the pin's own.

Each helper is called with the same arguments on the facade's module and on
the pin's module (loaded from the pinned checkout under a private name); the
messages they answer with are compared by their JSON dump.
"""
from __future__ import annotations

import logging

import protocore.runtime.context.manager as manager
import protocore.runtime.context.session_memory as session_memory
from protocore._rs import unbuilt_names
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_roles import ToolRoleMap
from protocore.contracts.types import (
    COMPACTION_REFERENCE_METADATA_KEY,
    SESSION_HISTORY_SEED_METADATA_KEY,
    Message,
    MessageRole,
    TextBlock,
    ThinkingBlock,
    ToolResultBlock,
    ToolUseBlock,
)

from test_ctx_values import _load

NAMES = ["_cap_running_summary", "_is_file_write_tool", "_ledger_message", "_parse_args", "_serialize_message",
         "_serialize_turns", "_summary_message", "_tag_seeded", "_tag_seeded_reference", "_tail_by_budget"]


def _pin():
    return _load("runtime/context/session_memory.py")


def _dump(message) -> dict:
    """The dump without the creation time, which each side stamps when it builds the message."""
    return message.model_dump(mode="json", exclude={"created_at"})


def _history() -> list[Message]:
    return [
        Message(role=MessageRole.user, content_blocks=[TextBlock(text="do the thing")]),
        Message(role=MessageRole.assistant, content_blocks=[
            ThinkingBlock(text="hmm"), TextBlock(text=""),
            ToolUseBlock(tool_call_id="c1", name="Write", arguments_json='{"path": "a.py", "content": "' + "x" * 300 + '"}'),
        ]),
        Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id="c1", content="ok " * 400)]),
        Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="done " * 50)]),
        Message(role=MessageRole.user, content_blocks=[], metadata={"k": 1}),
    ]


def test_every_name_is_built() -> None:
    left = set(unbuilt_names())
    assert "protocore.runtime.context.manager._logger" not in left
    assert not [n for n in NAMES if f"protocore.runtime.context.session_memory.{n}" in left]


def test_the_managers_logger_is_the_pins() -> None:
    # The pin's module is loaded under a private name, so its logger is named
    # after that; the pin names it after its module (``get_logger(__name__)``).
    assert isinstance(manager._logger, logging.Logger)
    assert manager._logger.name == "protocore.runtime.context.manager"
    assert manager._logger is logging.getLogger("protocore.runtime.context.manager")


def test_serialisation_and_arguments_answer_as_the_pin() -> None:
    pin = _pin()
    history = _history()
    for message in history:
        assert session_memory._serialize_message(message) == pin._serialize_message(message)
    for upto in range(len(history) + 1):
        assert session_memory._serialize_turns(history[:upto]) == pin._serialize_turns(history[:upto])
    for args in ("", "{}", '{"a": 1}', "[1, 2]", "nope", '"text"', '{"path": "p", "nested": {"x": [1]}}', "NaN"):
        block = ToolUseBlock(tool_call_id="c", name="Write", arguments_json=args)
        got = session_memory._parse_args(block)
        assert got == pin._parse_args(block)
        assert session_memory._parse_args(block) is not got
    roles = ToolRoleMap(roles={"Write": ["writes_path"], "Edit": ["edits_path"], "Read": ["reads_path"]})
    for name in ("Write", "Edit", "Read", "Other", ""):
        assert session_memory._is_file_write_tool(name, roles) == pin._is_file_write_tool(name, roles)


def test_caps_and_tails_answer_as_the_pin() -> None:
    pin = _pin()
    for cap in (0, 1, 10, 1000):
        rc = LoopConstants(session_memory_running_summary_token_cap=cap)
        for summary in ("", "short", "word " * 200, "x" * 5000 + "   "):
            assert session_memory._cap_running_summary(summary, rc) == pin._cap_running_summary(summary, rc)
    rc = LoopConstants()
    history = _history()
    for budget in (-1, 0, 1, 50, 300, 10_000):
        got = session_memory._tail_by_budget(history, budget, rc)
        want = pin._tail_by_budget(history, budget, rc)
        assert [id(m) for m in got] == [id(m) for m in want]


def test_made_messages_answer_as_the_pin() -> None:
    pin = _pin()
    for text in ("", "a summary", "multi\nline"):
        assert _dump(session_memory._summary_message(text)) == _dump(pin._summary_message(text))
        assert _dump(session_memory._ledger_message(text)) == _dump(pin._ledger_message(text))
    for message in _history():
        for ours, theirs in ((session_memory._tag_seeded, pin._tag_seeded),
                             (session_memory._tag_seeded_reference, pin._tag_seeded_reference)):
            got, want = ours(message), theirs(message)
            assert _dump(got) == _dump(want)
            assert got is not message and type(got) is type(message)
            assert got.metadata[SESSION_HISTORY_SEED_METADATA_KEY] is True
    tagged = session_memory._tag_seeded_reference(_history()[0])
    assert tagged.metadata[COMPACTION_REFERENCE_METADATA_KEY] is True
    assert SESSION_HISTORY_SEED_METADATA_KEY not in _history()[0].metadata
