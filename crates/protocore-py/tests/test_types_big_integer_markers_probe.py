# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An integer of any size in a ``dict[str, Any]`` field, and a dictionary shaped like the wheel's stand-in for one: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_big_integer_markers.py`` runs it on the reference
interpreter and on the wheel and compares.

The cases of a kind are asked three times: before the process has made an
integer past 64 bits, after, and (for an integer) in a second process that
reads what the first one put away (``pickle``), because what the wheel does
with an integer must not depend on what else the process has met.
"""
from __future__ import annotations

import asyncio
import copy
import json
import pickle
import subprocess
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

#: past the 4300 digits Python's own ``str()`` and ``int()`` refuse by default (no digit of it is ever read as text here)
HUGE = (1 << 16600) + 7
HUGE_DIGITS = ""


def answer(read: Callable[[], Any]) -> Any:
    try:
        value = read()
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__}
    return {"value": _plain(value)}


def _plain(value: Any) -> Any:
    if isinstance(value, bool) or value is None or isinstance(value, str):
        return value
    if isinstance(value, int):
        text = str(value) if value.bit_length() < 10_000 else f"<{value.bit_length()} bits, low {value % 10**9}>"
        return f"int:{text}"
    if isinstance(value, float):
        return f"float:{value!r}"
    if isinstance(value, dict):
        return {str(k): _plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_plain(v) for v in value]
    return repr(value)[:80]


#: what a host or a model may write: a dictionary of the shape any stand-in could take
SHAPES = {
    "digits": {"$protocore.int": "123456789012345678901"},
    "short digits": {"$protocore.int": "12"},
    "not digits": {"$protocore.int": "x"},
    "json text": {"$protocore.int": "[1,2]"},
    "hex": {"$protocore.int": "-1f"},
    "empty text": {"$protocore.int": ""},
    "number": {"$protocore.int": 5},
    "null": {"$protocore.int": None},
    "with a neighbour": {"$protocore.int": "123456789012345678901", "other": 1},
    "in a list": [{"$protocore.int": "123456789012345678901"}, {"$protocore.int": "x"}],
    "nested": {"deep": {"deeper": [{"$protocore.int": "98765432109876543210"}]}},
    "an escape shaped": {"$protocore.dict": {"$protocore.int": "123456789012345678901"}},
    "a prefix": {"$protocore.int.0123456789abcdef0123456789abcdef": "ff"},
}

WIDE = {"n": 2**70, "neg": -(2**70), "edge": 2**64, "list": [2**65, 1], "nest": {"k": 2**100}}
DEEP = {"huge": HUGE, "hugeneg": -HUGE, "in a list": [HUGE, 1], "n": 2**70}


def engine() -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=65536)),
        llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())


def stripped(history: list) -> list:
    history = copy.deepcopy(history)
    for message in history:
        message.pop("created_at", None)
    return history


def circle(message: Any) -> dict:
    """What a message becomes by the ways a process puts one away and gets it back."""
    from protocore.contracts.types import Message

    out: dict = {}
    out["dump"] = answer(lambda: message.model_dump(exclude={"created_at"})["metadata"])
    out["dump json mode"] = answer(lambda: message.model_dump(mode="json")["metadata"])
    out["dump_json"] = answer(lambda: json.loads(message.model_dump_json())["metadata"])
    out["dump_json text"] = answer(lambda: message.model_dump_json(exclude={"created_at"}))
    out["dump_json indent"] = answer(lambda: message.model_dump_json(indent=1, exclude={"created_at"}))
    out["read back from text"] = answer(lambda: Message.model_validate_json(message.model_dump_json()).model_dump()["metadata"])
    out["read back from a dump"] = answer(lambda: Message.model_validate(message.model_dump()).model_dump()["metadata"])
    out["copy"] = answer(lambda: message.model_copy().model_dump()["metadata"])
    out["deepcopy"] = answer(lambda: copy.deepcopy(message).model_dump()["metadata"])
    out["pickle"] = answer(lambda: pickle.loads(pickle.dumps(message)).model_dump()["metadata"])
    out["pickle json"] = answer(lambda: pickle.loads(pickle.dumps(message)).model_dump_json(exclude={"created_at"}))

    def snapshot() -> Any:
        target = engine()
        target.history = [message]
        return stripped(target.snapshot()["history"])[0]["metadata"]

    def resumed() -> Any:
        target = engine()
        target.history = [message]
        snap = target.snapshot()
        other = engine()
        asyncio.run(other.resume_from_snapshot(snap))
        return other.history[0].metadata

    def resumed_text() -> Any:
        target = engine()
        target.history = [message]
        snap = json.loads(json.dumps(target.snapshot(), default=str))
        other = engine()
        asyncio.run(other.resume_from_snapshot(snap))
        return other.history[0].metadata

    out["snapshot"] = answer(snapshot)
    out["snapshot then resume"] = answer(resumed)
    out["snapshot as text then resume"] = answer(resumed_text)
    return out


def other_process(message: Any) -> Any:
    """What a second process, which never met an integer past 64 bits, makes of a pickled message."""
    child = (
        "import pickle, sys, json\n"
        "from protocore.contracts.types import Message\n"
        "m = pickle.loads(sys.stdin.buffer.read())\n"
        "import asyncio\n"
        "from protocore.runtime.query_engine import QueryEngine\n"
        "out = {'dump': repr(m.model_dump(exclude={'created_at'})['metadata']),\n"
        "       'json': m.model_dump_json(exclude={'created_at'})}\n"
        "print(json.dumps(out))\n"
    )
    import os

    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    if len(sys.argv) > 1:
        env["PYTHONPATH"] = sys.argv[1]
    done = subprocess.run([sys.executable, "-P", "-c", child], input=pickle.dumps(message), capture_output=True, env=env)
    if done.returncode != 0:
        return {"raised": "child failed", "stderr": done.stderr.decode()[-300:] if False else ""}
    return json.loads(done.stdout)


def huge_text() -> str:
    """A message as JSON text whose metadata holds ``HUGE`` and its negation, written without ``str(int)``."""
    import decimal

    context = decimal.Context(prec=6000)
    digits = format(context.power(decimal.Decimal(2), 16600) + 7, "f")
    return '{"role":"user","metadata":{"huge":%s,"hugeneg":-%s,"list":[%s,1]}}' % (digits, digits, digits)


def limit_text(digits: int) -> str:
    """A message as JSON text whose metadata holds an integer of that many digits."""
    return '{"role":"user","metadata":{"h":%s}}' % ("1" + "0" * (digits - 1))


def main() -> dict:
    from protocore.contracts.types import Message, ToolCall, ToolResult
    from protocore.runtime.intent import fingerprint_arguments

    out: dict = {}

    def shapes(phase: str) -> None:
        for name, shape in SHAPES.items():
            message = Message(role="user", metadata={"k": copy.deepcopy(shape), "plain": 1})
            for route, got in circle(message).items():
                out[f"shape {name} {phase}: {route}"] = got
            out[f"shape {name} {phase}: tool call arguments"] = answer(
                lambda: ToolCall(name="t", arguments={"k": copy.deepcopy(shape)}).model_dump(exclude={"id"}))
            out[f"shape {name} {phase}: tool call json"] = answer(
                lambda: ToolCall(name="t", id="i", arguments={"k": copy.deepcopy(shape)}).model_dump_json())
            out[f"shape {name} {phase}: ui payload"] = answer(
                lambda: ToolResult(tool_call_id="c", content="x", ui_payload={"k": copy.deepcopy(shape)}).model_dump()["ui_payload"])
            out[f"shape {name} {phase}: fingerprint"] = answer(lambda: fingerprint_arguments("t", {"k": copy.deepcopy(shape)}))
            text = json.dumps({"role": "user", "metadata": {"k": shape}})
            out[f"shape {name} {phase}: validate json"] = answer(lambda: Message.model_validate_json(text).model_dump()["metadata"])
            out[f"shape {name} {phase}: validate dict"] = answer(lambda: Message.model_validate(json.loads(text)).model_dump()["metadata"])

    shapes("before any integer")
    wide = Message(role="user", metadata=copy.deepcopy(WIDE))
    for route, got in circle(wide).items():
        out[f"wide: {route}"] = got
    out["wide: other process"] = answer(lambda: other_process(wide))
    out["wide: other process, negative"] = answer(lambda: other_process(Message(role="user", metadata={"n": -(2**90)})))
    out["wide: other process, huge"] = answer(lambda: other_process(Message(role="user", metadata={"n": HUGE})))
    huge = Message(role="user", metadata=copy.deepcopy(DEEP))
    for route, got in circle(huge).items():
        out[f"huge: {route}"] = got
    out["huge: tool call"] = answer(lambda: ToolCall(name="t", id="i", arguments=copy.deepcopy(DEEP)).model_dump_json())
    out["huge: tool call dump"] = answer(lambda: ToolCall(name="t", id="i", arguments=copy.deepcopy(DEEP)).model_dump())
    out["huge: ui payload"] = answer(lambda: ToolResult(tool_call_id="c", content="x", ui_payload=copy.deepcopy(DEEP)).model_dump_json())
    out["huge: read from text"] = answer(lambda: Message.model_validate_json(huge_text()).model_dump()["metadata"])
    out["huge: read from text at the limit"] = answer(lambda: Message.model_validate_json(limit_text(4300)).model_dump()["metadata"])
    out["huge: read from text past the limit"] = answer(lambda: Message.model_validate_json(limit_text(4301)).model_dump()["metadata"])
    out["huge: read from text past the limit, second line"] = answer(
        lambda: Message.model_validate_json(limit_text(4301).replace('"metadata"', '\n "metadata"')).model_dump()["metadata"])
    out["wide: tool call"] = answer(lambda: ToolCall(name="t", id="i", arguments=copy.deepcopy(WIDE)).model_dump_json())
    out["wide: tool call dump"] = answer(lambda: ToolCall(name="t", id="i", arguments=copy.deepcopy(WIDE)).model_dump())
    out["wide: read from text"] = answer(
        lambda: Message.model_validate_json('{"role":"user","metadata":{"n":%d,"m":-%d}}' % (2**70, 2**90)).model_dump()["metadata"])
    out["wide: fingerprint"] = answer(lambda: fingerprint_arguments("t", copy.deepcopy(WIDE)))
    out["wide: fingerprint nested"] = answer(lambda: fingerprint_arguments("t", {"a": [{"b": 2**70}], "c": -(2**80)}))
    shapes("after an integer")
    out["wide: fingerprint after"] = answer(lambda: fingerprint_arguments("t", copy.deepcopy(WIDE)))
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
