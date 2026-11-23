# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Session seeding and the fold request encode what the wheel's messages can hold.

The pin's ``test_every_seed_encodes_whatever_the_input_holds`` and
``test_the_fold_request_and_parsed_entries_always_encode`` put unpaired
surrogates into message text. A message of the wheel refuses such a string
where it is built (docs/substitution.md, the unpaired-surrogate deviation), so
those inputs never reach session memory here. What is left of the property is
checked on every other kind of text the pin's tests use: astral characters,
Cyrillic, an escaped surrogate written out as text, line ends and a citation
prefix, in any mix.
"""
from __future__ import annotations

import json
import random

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock, ToolResultBlock, ToolUseBlock
from protocore.runtime.context import (
    SessionMemory,
    SessionSummary,
    build_session_seed,
    build_summary_delta_message,
    build_summary_delta_request,
    parse_summary_delta,
    plan_session_fold,
)

RC = LoopConstants()
PIECES = ["plain", "\U0001f600", "кириллица", "\\ud83d", "\n", "Cite: x", "{", '"', "\\"]


def _user(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


def _assistant(text: str) -> Message:
    return Message(role=MessageRole.assistant, content_blocks=[TextBlock(text=text)])


def _call(call_id: str, args: str) -> Message:
    return Message(role=MessageRole.assistant,
                   content_blocks=[ToolUseBlock(tool_call_id=call_id, name="Tool", arguments_json=args)])


def _result(call_id: str, text: str) -> Message:
    return Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id=call_id, content=text)])


POS = "test.position"


def _position(message: Message) -> int | None:
    value = message.metadata.get(POS)
    return value if isinstance(value, int) else None


def _stamp(messages: list[Message]) -> list[Message]:
    return [m.model_copy(update={"metadata": {**m.metadata, POS: i}}) for i, m in enumerate(messages)]


@pytest.mark.parametrize("lone", ["\ud83d", "\udc00"])
def test_an_unpaired_surrogate_is_refused_where_the_message_is_built(lone: str) -> None:
    with pytest.raises(UnicodeEncodeError, match="surrogates not allowed"):
        TextBlock(text=f"q {lone}")
    with pytest.raises(UnicodeEncodeError, match="surrogates not allowed"):
        ToolResultBlock(tool_call_id="c", content=f"r {lone}")


def test_every_seed_and_fold_plan_encodes_whatever_the_wheels_messages_hold() -> None:
    rng = random.Random(7)

    def text(n: int) -> str:
        return "".join(rng.choice(PIECES) for _ in range(n))

    for case in range(120):
        history: list[Message] = []
        for t in range(rng.randint(1, 4)):
            call_id = f"c{case}-{t}"
            args = json.dumps({"q": text(3), "body": text(rng.randint(0, 60)) * rng.randint(1, 6)})
            history += [_user(text(5)), _call(call_id, args), _result(call_id, text(rng.randint(1, 200))),
                        _assistant(text(10))]
        history = _stamp(history)
        # The summary is the pin's Python dataclass: it may hold an unpaired surrogate.
        memory = SessionMemory(summary=SessionSummary(entries={"REQUESTS": (text(4) + "\ud83d",)}),
                               turn_index=len(history) // 4)
        seed = build_session_seed(history, memory, rng.choice([300, 3000, 60_000]), RC, position=_position)
        plan = plan_session_fold(history, memory, rng.choice([300, 3000]), RC, position=_position)
        for message in seed.messages:
            message.model_dump_json().encode("utf-8")
        text_in = build_summary_delta_message(memory.summary, plan.source_messages or history)
        if text_in is not None:
            text_in.encode("utf-8")


def test_the_fold_request_and_parsed_entries_encode_from_the_wheels_messages() -> None:
    lone = "\ud83d"
    odd = "\U0001f600 кириллица \\ud83d"
    request = build_summary_delta_request(
        SessionSummary(entries={"REQUESTS": (f"bad {lone} entry",)}),
        [_user(f"q {odd}"), _result("c", f"r {odd}")],
        RC,
        model="m",
        thinking=False,
    )
    assert request is not None
    for message in request.messages:
        message.model_dump_json().encode("utf-8")
    delta = parse_summary_delta(f"REQUESTS:\n- keep {lone} this")
    delta.entries["REQUESTS"][0].encode("utf-8")
    assert "\\ud83d" in delta.entries["REQUESTS"][0]
