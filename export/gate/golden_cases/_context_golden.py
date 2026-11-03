# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Shared pieces of the context area's golden generators.

Imported by ``context_core.py``, ``request_budget.py`` and
``wire_format.py`` with the pinned checkout on ``sys.path``: building
messages with fixed timestamps, role maps, runtime constants with
overrides, seeded random transcripts, and writing the cases.
"""
from __future__ import annotations

import json
import random
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_roles import ToolArgumentSlot, ToolRole, ToolRoleMap
from protocore.contracts.types import (
    ImageRefBlock,
    Message,
    MessageRole,
    TextBlock,
    ThinkingBlock,
    ToolResultBlock,
    ToolResultImage,
    ToolUseBlock,
)

EPOCH = datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC)


def at(index: int) -> datetime:
    return EPOCH + timedelta(seconds=index)


def msg(index: int, role: str, blocks: list[Any], **fields: Any) -> Message:
    return Message(role=MessageRole(role), content_blocks=blocks, created_at=at(index), **fields)


def dump_history(history: list[Message]) -> list[dict]:
    return [message.model_dump(mode="json") for message in history]


def role_map(roles: dict[str, list[str]], aliases: dict[str, list[str]]) -> ToolRoleMap:
    return ToolRoleMap.declare(
        {name: [ToolRole(r) for r in held] for name, held in roles.items()},
        argument_aliases={ToolArgumentSlot(slot): names for slot, names in aliases.items()},
    )


def role_map_json(roles: dict[str, list[str]], aliases: dict[str, list[str]]) -> dict:
    return {"roles": roles, "aliases": aliases}


def rc_with(overrides: dict[str, Any]) -> LoopConstants:
    return LoopConstants(**overrides) if overrides else LoopConstants()


def write_cases(out: Path, cases: list[dict]) -> None:
    out.parent.mkdir(parents=True, exist_ok=True)
    with out.open("w", encoding="utf-8") as handle:
        for case in cases:
            handle.write(json.dumps(case, ensure_ascii=False, sort_keys=False) + "\n")


def _use(call_id: str, name: str, args: dict | str) -> ToolUseBlock:
    text = args if isinstance(args, str) else json.dumps(args, ensure_ascii=False)
    return ToolUseBlock(tool_call_id=call_id, name=name, arguments_json=text)


def _result(call_id: str, content: str, **fields: Any) -> ToolResultBlock:
    return ToolResultBlock(tool_call_id=call_id, content=content, **fields)


def scenario_transcripts() -> list[tuple[str, list[Message], set[str]]]:
    """Hand-written histories, each with the ids a caller pins."""
    out: list[tuple[str, list[Message], set[str]]] = []
    # Read, then a successful write of the same file: the read's pin is lifted.
    out.append(("read_then_write", [
        msg(0, "user", [TextBlock(text="edit a.py")]),
        msg(1, "assistant", [_use("r1", "Read", {"path": "./src/a.py"})]),
        msg(2, "tool", [_result("r1", "print(1)\n" * 3)]),
        msg(3, "assistant", [_use("w1", "Write", {"file_path": "src/a.py", "content": "x"})]),
        msg(4, "tool", [_result("w1", "ok")]),
        msg(5, "assistant", [_use("r2", "Read", {"path": "src//a.py"})]),
        msg(6, "tool", [_result("r2", "x")]),
    ], {"r1", "r2"}))
    # A failed write lifts nothing; an in-flight write lifts the pin at once.
    out.append(("failed_and_inflight", [
        msg(0, "assistant", [_use("r1", "Read", {"path": "/abs/b.txt"})]),
        msg(1, "tool", [_result("r1", "old", metadata={"retention": "pinned"})]),
        msg(2, "assistant", [_use("w1", "Edit", {"path": "/abs/b.txt"})]),
        msg(3, "tool", [_result("w1", "boom", is_error=True)]),
        msg(4, "assistant", [_use("r3", "Read", {"path": "/abs/c.txt"})]),
        msg(5, "tool", [_result("r3", "c", metadata={"keep": "true"})]),
        msg(6, "assistant", [_use("w2", "Append", {"path": "/abs/c.txt"})]),
    ], set()))
    # A read beside a write in one message answers about the file before it.
    out.append(("same_message", [
        msg(0, "assistant", [_use("r1", "Read", {"path": "d"}), _use("w1", "Write", {"path": "d"})]),
        msg(1, "tool", [_result("r1", "before", metadata={"keep": True}), _result("w1", "done")]),
        msg(2, "assistant", [_use("r2", "Read", {"path": "e"})]),
        msg(3, "tool", [_result("r2", "e", path="/root/e")]),
        msg(4, "assistant", [_use("w2", "Write", {"path": "/root/e"})]),
        msg(5, "tool", [_result("w2", "done", path="/root/e")]),
    ], {"r1"}))
    # Aliased spellings, a compacted placeholder, malformed and non-object arguments.
    out.append(("aliases_and_noise", [
        msg(0, "assistant", [_use("c1", "cat", {"target": "f.md"}), _use("c2", "cat", "{not json"),
                             _use("c3", "cat", "[\"path\"]")]),
        msg(1, "tool", [_result("c1", "f"), _result("c2", "?"), _result("c3", "[]")]),
        msg(2, "assistant", [_use("p1", "patch", {"target": "./f.md"}), _use("p2", "put", {"path": "", "file_path": "f.md"})]),
        msg(3, "tool", [_result("p1", "ok"), _result("p2", "ok")]),
        msg(4, "assistant", [_use("c4", "cat", {"path": "g", "nan": float("nan")})]),
        msg(5, "tool", [_result("c4", "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|blob|ab|3|tool_result||")]),
        msg(6, "assistant", [_use("c5", "Grep", {"pattern": "x"})]),
        msg(7, "tool", [_result("c5", "hits"), _result("orphan", "no call")]),
    ], {"c1", "orphan"}))
    out.append(("empty", [], set()))
    return out


_NAMES = ["Read", "Write", "Edit", "Append", "Grep", "Seal", "cat", "put", "patch", "Other"]
_PATHS = ["a.py", "./a.py", "a.py/", "/w/a.py", "b/../a.py", "b.txt", "//x/y", "dir/c", "dir/./c", ""]


def random_transcript(seed: int) -> tuple[str, list[Message], set[str]]:
    rng = random.Random(seed)
    history: list[Message] = []
    pinned: set[str] = set()
    index = 0
    pending: list[str] = []
    for turn in range(rng.randint(1, 14)):
        uses = []
        for k in range(rng.randint(1, 3)):
            call_id = f"t{seed}_{turn}_{k}"
            name = rng.choice(_NAMES)
            key = rng.choice(["path", "file_path", "target", "other"])
            args: dict | str = {key: rng.choice(_PATHS)}
            if rng.random() < 0.1:
                args = "{broken"
            uses.append(_use(call_id, name, args))
            if rng.random() < 0.3:
                pinned.add(call_id)
        history.append(msg(index, "assistant", uses))
        index += 1
        results = []
        for use in uses:
            if rng.random() < 0.12:
                pending.append(use.tool_call_id)
                continue
            metadata: dict[str, Any] = {}
            roll = rng.random()
            if roll < 0.1:
                metadata["retention"] = "pinned"
            elif roll < 0.2:
                metadata["keep"] = rng.choice([True, "true", "yes", 1])
            results.append(_result(
                use.tool_call_id,
                rng.choice(["ok", "line\n" * rng.randint(1, 4), "Ж" * rng.randint(1, 5)]),
                is_error=rng.random() < 0.15,
                path=rng.choice([None, None, rng.choice(_PATHS)]) or None,
                metadata=metadata,
            ))
        if results:
            history.append(msg(index, "tool", results))
            index += 1
        if rng.random() < 0.2:
            history.append(msg(index, "user", [TextBlock(text="go on")]))
            index += 1
    return f"random{seed}", history, pinned


__all__ = [
    "EPOCH",
    "ImageRefBlock",
    "ThinkingBlock",
    "ToolResultImage",
    "at",
    "dump_history",
    "msg",
    "random_transcript",
    "rc_with",
    "role_map",
    "role_map_json",
    "scenario_transcripts",
    "write_cases",
]
