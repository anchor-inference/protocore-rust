# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A keep-reads search the engine gives up on keeps that record only.

``compaction_mask_keep_reads_pattern`` with a look-around runs in a
backtracking machine with a budget (deviation 17 of ``docs/native.md``);
Python's ``re`` has none. A search given up on one long record says nothing
about the pattern: the record's call is kept (its output left unmasked), and
every other record is answered as the pin answers it - the masking tier is
not failed for it on every pass.
"""
from __future__ import annotations

import pytest

import protocore.runtime.context.compaction as compaction
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, ToolUseBlock

#: Exponential in a backtracking engine; the look-ahead puts it in the machine.
EXPONENTIAL = r"((?=a)a|(?=a)aa)*c"


def _call(call_id: str, arguments: str) -> Message:
    return Message(role=MessageRole.assistant,
                   content_blocks=[ToolUseBlock(tool_call_id=call_id, name="Read", arguments_json=arguments)])


def test_a_record_the_search_gives_up_on_is_kept_and_the_others_are_answered() -> None:
    rc = LoopConstants(compaction_mask_keep_reads_pattern=EXPONENTIAL)
    history = [
        _call("matches", '{"path": "ac"}'),
        _call("gives-up", '{"path": "' + "a" * 64 + '"}'),
        _call("no-match", '{"path": "bbb"}'),
    ]
    for _ in range(3):
        assert compaction._kept_read_ids(history, rc) == frozenset({"matches", "gives-up"})


def test_the_records_the_pin_answers_are_answered_alike() -> None:
    rc = LoopConstants(compaction_mask_keep_reads_pattern=EXPONENTIAL)
    history = [_call("matches", '{"path": "ac"}'), _call("no-match", '{"path": "bbb"}')]
    assert compaction._kept_read_ids(history, rc) == frozenset({"matches"})


def test_a_pattern_the_engine_cannot_read_is_still_re_error() -> None:
    import re

    rc = LoopConstants(compaction_mask_keep_reads_pattern="(unclosed")
    with pytest.raises(re.error):
        compaction._kept_read_ids([_call("c1", "{}")], rc)
