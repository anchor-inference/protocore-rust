# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Private helpers of ``protocore.runtime.query`` that look a call up in the
transcript, over the reference's duck-typed engine (``history``, ``config``,
``pending_interrupts``): the extension's functions read it as the reference
does.
"""
from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

from protocore._rs.runtime import query as native
from protocore.contracts.interrupt import InterruptKind, InterruptResolutionError, PendingInterrupt
from protocore.contracts.types import (
    Message,
    MessageRole,
    ToolResultBlock,
    ToolUseBlock,
)
from protocore.runtime.query import TERMINAL_TOOL_METADATA_KEY


def _use(call_id: str, name: str, arguments: object) -> Message:
    return Message(
        role=MessageRole.assistant,
        content_blocks=[ToolUseBlock(tool_call_id=call_id, name=name, arguments_json=json.dumps(arguments))],
    )


def _result(call_id: str, *, terminal: bool = False, is_error: bool = False) -> Message:
    metadata = {TERMINAL_TOOL_METADATA_KEY: True} if terminal else {}
    return Message(
        role=MessageRole.tool,
        content_blocks=[ToolResultBlock(tool_call_id=call_id, content="x", is_error=is_error, metadata=metadata)],
    )


def _engine(history: list[Message], *, expected: str | None = None, pending=()) -> SimpleNamespace:
    return SimpleNamespace(
        history=history,
        config=SimpleNamespace(expected_terminal_tool=expected),
        pending_interrupts=list(pending),
        open_intents=[],
    )


def test_the_lookups_answer_the_call_they_are_asked_for() -> None:
    engine = _engine([_use("a", "final_answer", {}), _result("a", terminal=True), _use("b", "Read", {}), _result("b")])
    assert native._tool_name_for_call_id(engine, "a") == "final_answer"
    assert native._tool_name_for_call_id(engine, "nope") is None
    assert native._history_has_tool_result(engine, "b") is True
    assert native._history_has_tool_result(engine, "c") is False
    assert native._history_tool_result_is_terminal(engine, "a") is True
    assert native._history_tool_result_is_terminal(engine, "b") is False


def test_a_terminal_result_of_another_tool_does_not_answer_a_declared_terminal_tool() -> None:
    history = [_use("a", "Write", {}), _result("a", terminal=True)]
    assert native._history_tool_result_is_terminal(_engine(history, expected="final_answer"), "a") is False
    assert native._history_tool_result_is_terminal(_engine(history, expected="Write"), "a") is True
    errored = [_use("a", "Write", {}), _result("a", terminal=True, is_error=True)]
    assert native._history_tool_result_is_terminal(_engine(errored), "a") is False


def test_a_parked_call_is_rebuilt_from_the_transcript() -> None:
    engine = _engine([_use("a", "Read", {"path": "x"})])
    call = native._tool_call_from_history(engine, "a")
    assert (call.id, call.name, call.arguments) == ("a", "Read", {"path": "x"})
    with pytest.raises(InterruptResolutionError, match="'missing'"):
        native._tool_call_from_history(engine, "missing")
    broken = _engine([Message(role=MessageRole.assistant, content_blocks=[
        ToolUseBlock(tool_call_id="b", name="Read", arguments_json="not json")
    ])])
    assert native._tool_call_from_history(broken, "b").arguments == {}


def test_corrected_input_rewrites_the_transcript_entry() -> None:
    engine = _engine([_use("a", "Read", {"path": "x"})])
    call = native._tool_call_from_history(engine, "a")
    corrected = native._apply_updated_input(engine, call, {"path": "y"})
    assert corrected.arguments == {"path": "y"}
    assert native._tool_call_from_history(engine, "a").arguments == {"path": "y"}


def test_parsed_arguments_keep_text_that_is_not_json() -> None:
    assert native._parsed_arguments('{"a": 1}') == {"a": 1}
    assert native._parsed_arguments("") == {}
    assert native._parsed_arguments("not json") == "not json"


def _parked(call_id: str, kind: InterruptKind = InterruptKind.approval) -> PendingInterrupt:
    return PendingInterrupt(
        interrupt_id=f"int-{call_id}",
        kind=kind,
        tool_call_id=call_id,
        tool_name="Read",
        payload={},
        created_at_ms=0,
    )


def test_an_approval_must_match_the_parked_call() -> None:
    history = [_use("a", "Read", {"path": "x"})]
    engine = _engine(history, pending=[_parked("a")])
    native._assert_history_has_matching_pending_tool_use(
        engine, SimpleNamespace(id="a", name="Read", arguments={"path": "x"})
    )
    with pytest.raises(ValueError, match="pending tool input: a"):
        native._assert_history_has_matching_pending_tool_use(
            engine, SimpleNamespace(id="a", name="Read", arguments={"path": "y"})
        )
    with pytest.raises(ValueError, match="pending tool name: a"):
        native._assert_history_has_matching_pending_tool_use(
            engine, SimpleNamespace(id="a", name="Write", arguments={"path": "x"})
        )
    with pytest.raises(ValueError, match=r"expected one of \['a'\], got 'b'"):
        native._assert_history_has_matching_pending_tool_use(
            engine, SimpleNamespace(id="b", name="Read", arguments={})
        )
    question = _engine(history, pending=[_parked("a", InterruptKind.question)])
    with pytest.raises(ValueError, match="not a parked approval"):
        native._assert_history_has_matching_pending_tool_use(
            question, SimpleNamespace(id="a", name="Read", arguments={"path": "x"})
        )
