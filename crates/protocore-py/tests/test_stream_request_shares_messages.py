# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``build_llm_request`` is ``LLMRequest(...)`` over the caller's objects.

The reference builds the request with the model's constructor
(``query.py:1768-1776``), and Pydantic takes an instance of a field's model
as it is: the request holds the caller's own messages and tools, nothing is
dumped and read back. The native function makes the same request over the
values those objects already hold.
"""
from __future__ import annotations

import pytest

from protocore.contracts.llm import CacheBreakpoint, LLMObservabilityContext, LLMRequest
from protocore.contracts.types import (
    Message,
    MessageRole,
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResultBlock,
    ToolUseBlock,
)
from protocore.runtime.query import build_llm_request


def _history(n: int = 6) -> list[Message]:
    history = [Message(role=MessageRole.system, content_blocks=[TextBlock(text="You are an agent.")])]
    for i in range(n):
        history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"question {i}")]))
        history.append(
            Message(
                role=MessageRole.assistant,
                content_blocks=[ToolUseBlock(tool_call_id=f"c{i}", name="Read", arguments_json="{}")],
                metadata={"turn": i},
            )
        )
        history.append(
            Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id=f"c{i}", content=f"file {i}")])
        )
    return history


def _tool(name: str = "Read") -> ToolDefinition:
    return ToolDefinition(
        name=name,
        description=f"{name} a file",
        parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=["path"]),
    )


def _as_the_constructor(history, tools, **extra) -> LLMRequest:
    return LLMRequest(
        model="m",
        messages=list(history),
        tools=list(tools),
        max_tokens=512,
        temperature=None,
        extra=extra,
        observability=None,
    )


def test_the_request_holds_the_callers_own_messages_and_tools():
    history, tools = _history(), [_tool("Read"), _tool("Write")]
    request = build_llm_request(model="m", messages=history, max_tokens=512, tools=tools)
    assert isinstance(request, LLMRequest)
    assert request.messages is not history, "list(messages): a list of its own"
    assert len(request.messages) == len(history)
    assert all(held is given for held, given in zip(request.messages, history))
    assert all(held is given for held, given in zip(request.tools, tools))
    # A list the caller goes on changing is not the request's.
    history.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text="later")]))
    assert len(request.messages) == len(history) - 1


def test_it_is_the_request_the_constructor_makes():
    history, tools = _history(), [_tool()]
    request = build_llm_request(
        model="m",
        messages=tuple(history),
        max_tokens=512,
        tools=tuple(tools),
        thinking_enabled=True,
        reasoning_effort="low",
        tool_choice_required=True,
        response_format={"type": "json_object"},
        volatile_suffix_messages=2,
    )
    built = _as_the_constructor(
        history,
        tools,
        enable_thinking=True,
        reasoning_effort="low",
        tool_choice_required=True,
        response_format={"type": "json_object"},
        volatile_suffix_messages=2,
    )
    assert request == built
    assert request.model_fields_set == built.model_fields_set == {
        "model",
        "messages",
        "tools",
        "max_tokens",
        "temperature",
        "extra",
        "observability",
    }
    assert list(request.extra) == list(built.extra)
    for mode in ("python", "json"):
        assert request.model_dump(mode=mode) == built.model_dump(mode=mode)
        # What each message left unset stays unset, as in the model the
        # constructor makes of the same instances.
        assert request.model_dump(mode=mode, exclude_unset=True) == built.model_dump(mode=mode, exclude_unset=True)
    assert request.model_dump_json() == built.model_dump_json()
    assert LLMRequest.model_validate_json(request.model_dump_json()) == built
    assert request.model_copy(update={"max_tokens": 7}).max_tokens == 7


def test_a_message_changed_in_place_before_the_call_is_sent_as_it_stands():
    history = _history(2)
    changed = history[2]
    changed.metadata["note"] = "added in place"
    request = build_llm_request(model="m", messages=history, max_tokens=64)
    assert request.messages[2] is changed
    assert request.model_dump(mode="json")["messages"][2]["metadata"] == {"turn": 0, "note": "added in place"}
    assert request == _as_the_constructor(history, []).model_copy(update={"max_tokens": 64})


def test_the_placement_hints_and_the_context_are_the_callers():
    history = _history(1)
    hints = (CacheBreakpoint(message_index=0, cache_control_type="ephemeral", rationale="system"),)
    context = LLMObservabilityContext(tenant_id="t", run_id="r", call_purpose="run")
    request = build_llm_request(
        model="m",
        messages=history,
        max_tokens=64,
        cache_breakpoints=hints,
        observability=context,
        forced_tool_choice="Read",
        tool_choice_required=True,
    )
    # `extra["cache_breakpoints"] = cache_breakpoints`: the object given.
    assert request.extra["cache_breakpoints"] is hints
    assert request.extra["forced_tool_choice"] == "Read"
    assert "tool_choice_required" not in request.extra
    assert request.observability == context
    assert list(request.extra) == ["cache_breakpoints", "forced_tool_choice"]


def test_keys_land_in_extra_only_when_supplied():
    request = build_llm_request(model="m", messages=_history(1), max_tokens=64)
    assert request.extra == {}
    assert request.tools == []
    assert request.temperature is None and request.observability is None
    with pytest.raises(ValueError, match="must be given together"):
        build_llm_request(model="m", messages=_history(1), max_tokens=64, thinking_enabled=True)


class _Dumped:
    """Not a ``Message``: something that dumps as one."""

    def __init__(self, message: Message) -> None:
        self._message = message

    def model_dump_json(self, **kwargs) -> str:
        return self._message.model_dump_json(**kwargs)


def test_a_message_that_is_not_an_instance_is_read_through_its_dump():
    history = _history(1)
    request = build_llm_request(model="m", messages=[history[0], _Dumped(history[1])], max_tokens=64)
    assert all(isinstance(message, Message) for message in request.messages)
    assert request.model_dump(mode="json")["messages"] == [m.model_dump(mode="json") for m in history[:2]]


def test_a_mapping_is_validated_into_a_message_as_the_constructor_does():
    given = {"role": "user", "content_blocks": [{"type": "text", "text": "hi"}]}
    request = build_llm_request(model="m", messages=[given], tools=[], max_tokens=16)
    assert isinstance(request.messages[0], Message)
    assert request.messages[0].role is MessageRole.user
    made = LLMRequest(model="m", messages=[given], tools=[], max_tokens=16)
    # Each validation stamps its own `created_at`.
    assert request.model_copy(update={"messages": made.messages}) == made


def test_the_placement_hints_are_the_callers_for_a_message_read_through_its_dump():
    history = _history(1)
    hints = (CacheBreakpoint(message_index=0, cache_control_type="ephemeral", rationale="system"),)
    request = build_llm_request(
        model="m", messages=[history[0], _Dumped(history[1])], max_tokens=64, cache_breakpoints=hints
    )
    assert request.extra["cache_breakpoints"] is hints


def test_what_a_reader_of_the_request_gets_is_what_a_provider_gets():
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.request_budget import estimate_request_prompt_tokens

    history, tools = _history(), [_tool()]
    rc = LoopConstants(model_context_window=8_192)
    request = build_llm_request(model="m", messages=history, max_tokens=512, tools=tools)
    built = _as_the_constructor(history, tools)
    assert estimate_request_prompt_tokens(request, rc) == estimate_request_prompt_tokens(built, rc)
    # Read after its fields were: the same request still.
    assert [m.text for m in request.messages] == [m.text for m in history]
    assert estimate_request_prompt_tokens(request, rc) == estimate_request_prompt_tokens(built, rc)
    assert request == built
