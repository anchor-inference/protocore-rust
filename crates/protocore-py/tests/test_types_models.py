# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the model base does beyond a frozen record: a mutable model, a deep
copy that copies the objects it holds, nested models read back as instances,
and the native dataclasses of the contracts."""
from __future__ import annotations

import copy
import dataclasses
import pickle

import pytest

from protocore.contracts.interrupt import InterruptKind, PendingInterrupt
from protocore.contracts.types import Message, RunState, RunStatus, TextBlock, ToolUseBlock
from protocore.runtime.events.envelope import TurnEvent
from protocore.runtime.events.types import EventType


def test_a_mutable_model_takes_an_assignment_and_dumps_it() -> None:
    state = RunState(run_id="r", tenant_id="t", status="running")
    state.status = RunStatus.completed
    state.current_turn = 4
    assert state.status is RunStatus.completed
    dumped = state.model_dump(mode="json")
    assert dumped["status"] == "completed" and dumped["current_turn"] == 4
    assert {"status", "current_turn"} <= state.model_fields_set
    assert copy.copy(state) == state and state.model_copy().current_turn == 4


def test_a_mutable_model_is_not_hashable_and_refuses_an_unknown_field() -> None:
    state = RunState(run_id="r", tenant_id="t", status="running")
    with pytest.raises(TypeError, match="unhashable type: 'RunState'"):
        hash(state)
    with pytest.raises(ValueError, match='"RunState" object has no field "nope"'):
        state.nope = 1


def test_a_frozen_model_still_refuses_an_assignment() -> None:
    import pydantic

    with pytest.raises(pydantic.ValidationError):
        TextBlock(text="a").text = "b"


def test_a_deep_copy_does_not_share_the_payload() -> None:
    event = TurnEvent(type=next(iter(EventType)), run_id="r", payload={"nested": {"a": 1}})
    copied = copy.deepcopy(event)
    copied.payload["nested"]["a"] = 2
    assert event.payload["nested"]["a"] == 1


def test_nested_blocks_read_back_as_their_classes_and_dump_as_dicts() -> None:
    message = Message(role="assistant", content_blocks=[
        {"kind": "text", "text": "hi"},
        {"kind": "tool_use", "tool_call_id": "c", "name": "Read", "arguments_json": "{}"},
    ])
    assert isinstance(message.content_blocks, tuple)
    assert [type(b) for b in message.content_blocks] == [TextBlock, ToolUseBlock]
    dumped = message.model_dump()
    assert isinstance(dumped["content_blocks"], tuple)
    assert all(isinstance(b, dict) for b in dumped["content_blocks"])
    assert message.text == "hi"


def test_a_native_dataclass_is_a_dataclass() -> None:
    parked = PendingInterrupt("i", InterruptKind.approval, "c")
    assert dataclasses.is_dataclass(parked)
    assert [f.name for f in dataclasses.fields(parked)][:3] == ["interrupt_id", "kind", "tool_call_id"]
    assert dataclasses.replace(parked, tool_name="Bash").tool_name == "Bash"
    assert pickle.loads(pickle.dumps(parked)) == parked
    with pytest.raises(dataclasses.FrozenInstanceError):
        parked.kind = InterruptKind.question


def _tool():
    from protocore.contracts.types import ToolDefinition

    return ToolDefinition(name="Read", description="d",
                          parameters={"properties": {"a": {"type": "string"}}, "required": ["a"]})


def test_a_dict_changed_in_place_is_what_the_model_dumps_and_compares() -> None:
    tool = _tool()
    assert tool.parameters.properties is tool.parameters.properties
    before = tool.model_dump_json()
    tool.parameters.properties["b"] = {"type": "integer"}
    assert '"b"' in tool.parameters.model_dump_json()
    assert '"b"' in tool.model_dump_json() and tool.model_dump_json() != before
    assert tool.model_dump()["parameters"]["properties"]["b"] == {"type": "integer"}
    assert tool != _tool()


def test_a_list_changed_in_place_is_what_the_model_dumps() -> None:
    tool = _tool()
    tool.parameters.required.append("b")
    assert tool.parameters.model_dump()["required"] == ["a", "b"]
    assert tool.model_dump(mode="json")["parameters"]["required"] == ["a", "b"]


def test_a_nested_model_changed_through_its_container_is_what_the_parent_dumps() -> None:
    message = Message(role="user", content_blocks=[{"kind": "text", "text": "hi"}], metadata={"k": 1})
    message.metadata["k"] = 2
    assert message.model_dump(mode="json")["metadata"] == {"k": 2}
    assert message != Message(role="user", content_blocks=[{"kind": "text", "text": "hi"}], metadata={"k": 1})
    assert message.model_copy().metadata == {"k": 2}


def test_a_python_subclass_declares_fields_of_its_own() -> None:
    import pydantic
    from pydantic import Field

    class Tagged(TextBlock):
        topics: list[str] | None = Field(default=None, max_length=2, description="Short tags.")

    made = Tagged(text="hi", topics=["a"])
    assert isinstance(made, TextBlock) and made.text == "hi" and made.topics == ["a"]
    assert Tagged(text="x").topics is None
    assert made.model_dump()["topics"] == ["a"] and made.model_dump()["text"] == "hi"
    assert '"topics":["a"]' in made.model_dump_json()
    assert "topics" in Tagged.model_fields and "text" in Tagged.model_fields
    schema = Tagged.model_json_schema()
    assert schema["properties"]["topics"]["description"] == "Short tags."
    assert Tagged.model_validate({"text": "v", "topics": ["b"]}).topics == ["b"]
    assert made == Tagged(text="hi", topics=["a"]) and made != Tagged(text="hi", topics=["b"])
    with pytest.raises(pydantic.ValidationError):
        Tagged(text="hi", topics=["a", "b", "c"])
