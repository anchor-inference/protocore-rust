# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A conversation of twenty turns with four tools, on a real model.

One engine takes every turn on one history (re-armed between turns, as a host
does for the next question of a session). The tools are a read, a listing, a
computation and the core's own AskUser, answered by the host automatically.
What is checked is what a host relies on: every turn settles, every call has
its result, the user's twenty messages are all in the history in order, each
model round reports its usage, and the answers use what the tools returned.
"""
from __future__ import annotations

import time

import pytest

from protocore.contracts.types import MessageRole
from protocore.runtime.events import EventType
from protocore.runtime.loop_state import LoopState

from _harness import (
    FILES,
    build_run,
    close_provider,
    evaluate,
    event_counts,
    make_provider,
    texts,
    tool_pairs,
)

pytestmark = pytest.mark.live

TURNS = 20
_WORDS = {path: text.rsplit(" ", 1)[-1].rstrip(".") for path, text in FILES.items()}


def _prompt(index: int) -> tuple[str, str, str]:
    """(kind, prompt, expected substring of the answer or '')."""
    kind = ("calc", "read", "list", "ask", "chat")[index % 5]
    if kind == "calc":
        a, b, c = 7919 + 37 * index, 104729 + 11 * index, 3571 + index
        expression = f"{a}*{b}+{c}"
        return kind, f"Use the Calc tool to compute {expression}. Reply with the number only.", str(evaluate(expression))
    if kind == "read":
        path = f"notes/{index % 20:02d}.txt"
        return kind, f"Read {path} with the ReadFile tool and reply with its code word only.", _WORDS[path]
    if kind == "list":
        return kind, "Use the ListFiles tool on the directory notes and reply with how many files it has, digits only.", "20"
    if kind == "ask":
        return (
            kind,
            "Use the AskUser tool to ask me which colour I prefer (one question, allow a custom answer). "
            "Then reply with that colour only.",
            "blue",
        )
    return kind, f"Reply with the word 'ack' followed by the number {index}.", str(index)


async def test_twenty_turns_with_tools(provider_kind: str, live_url: str, record) -> None:
    provider = make_provider(provider_kind, live_url)
    run = build_run(
        provider,
        system_prompt_sections=(
            "You are an assistant in an automated test. When a request names a tool, you MUST call that tool "
            "and use its result; never compute, guess or answer from memory instead. Answer in one short line.",
        ),
    )
    per_turn: list[dict[str, object]] = []
    started = time.perf_counter()
    try:
        for index in range(TURNS):
            kind, prompt, expected = _prompt(index)
            t0 = time.perf_counter()
            events = await run.turn(prompt)
            seconds = time.perf_counter() - t0
            assert run.engine.state is LoopState.COMPLETED, (index, run.engine.state)
            stops = [e for e in events if e.type is EventType.MESSAGE_STOP]
            assert stops, index
            usage = [e.payload.get("tokens_used") or {} for e in stops]
            assert all(int(u.get("input", 0)) > 0 for u in usage), (index, usage)
            answer = texts(run.history(), MessageRole.assistant)[-1] if texts(run.history(), MessageRole.assistant) else ""
            per_turn.append(
                {
                    "kind": kind,
                    "seconds": round(seconds, 3),
                    "rounds": len(stops),
                    "tools": [e.payload.get("tool_name") for e in events if e.type is EventType.TOOL_USE_START],
                    "correct": bool(expected) and expected.lower() in answer.lower(),
                    "input_tokens": sum(int(u.get("input", 0)) for u in usage),
                    "output_tokens": sum(int(u.get("output", 0)) for u in usage),
                }
            )
    finally:
        await close_provider(provider)

    history = run.history()
    users = texts(history, MessageRole.user)
    prompts = [_prompt(index)[1] for index in range(TURNS)]
    assert [text for text in users if text in prompts] == prompts
    uses, results = tool_pairs(history)
    assert uses == results, "every call has exactly one result, in order"
    tool_calls = sum(len(turn["tools"]) for turn in per_turn)  # type: ignore[arg-type]
    correct = sum(1 for turn in per_turn if turn["correct"])
    asked = sum(1 for turn in per_turn if "AskUser" in turn["tools"])  # type: ignore[operator]
    counts = event_counts(run.events)
    record(
        provider=provider_kind,
        turns=TURNS,
        seconds=round(time.perf_counter() - started, 2),
        tool_calls=tool_calls,
        ask_user=asked,
        answered=len(run.answered),
        correct=correct,
        messages=len(history),
        input_tokens=sum(int(t["input_tokens"]) for t in per_turn),  # type: ignore[call-overload]
        output_tokens=sum(int(t["output_tokens"]) for t in per_turn),  # type: ignore[call-overload]
        events=counts,
        per_turn=per_turn,
    )
    # The model is real, so the floor is loose; what may not happen is a turn
    # that lost its tools or its answers.
    assert tool_calls >= 10, per_turn
    assert asked >= 2 and len(run.answered) >= asked, per_turn
    assert correct >= 14, per_turn
    assert counts.get(EventType.TOOL_RESULT.value, 0) >= tool_calls - asked
