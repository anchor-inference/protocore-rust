# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``resume_from_snapshot`` with ``Message`` objects in ``history``: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_resume_message_history.py`` runs it on the reference
interpreter and on the wheel and compares.

The pin restores ``[Message.model_validate(m) for m in history]``: a ``Message``
is taken as it is (the object itself stays the history's), a mapping is
validated, anything else is a ``ValidationError``.
"""
from __future__ import annotations

import asyncio
import copy
import datetime
import json
import re
import sys
from types import SimpleNamespace
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def answer(read: Callable[[], Any]) -> Any:
    try:
        value = read()
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__, "message": re.sub(r"0x[0-9a-fA-F]+", "0x", str(error).split("\n")[0])[:200]}
    return {"value": _plain(value)}


def _plain(value: Any) -> Any:
    if isinstance(value, int) and not isinstance(value, bool):
        return f"int:{value}"
    if isinstance(value, dict):
        return {str(k): _plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_plain(v) for v in value]
    if isinstance(value, float):
        return f"float:{value!r}"
    return value if isinstance(value, (str, bool, type(None))) else re.sub(r"0x[0-9a-fA-F]+", "0x", repr(value))[:100]


def _stripped(snapshot: dict) -> dict:
    snapshot = copy.deepcopy(snapshot)
    snapshot.pop("run_deadline_elapsed_seconds", None)
    snapshot.pop("run_started_epoch", None)
    for message in snapshot.get("history", []):
        message.pop("created_at", None)
    return snapshot


def main() -> dict:
    from protocore.contracts.llm import LLMResponse  # noqa: F401
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import (
        Message,
        MessageRole,
        TextBlock,
        ToolResultBlock,
        ToolUseBlock,
    )
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    def engine() -> QueryEngine:
        return QueryEngine(
            config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                     rc=LoopConstants(model_context_window=65536)),
            llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
            event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
            skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())

    def resumed(history: Any, **more: Any) -> QueryEngine:
        target = engine()
        snapshot = copy.deepcopy(target.snapshot())
        snapshot["history"] = history
        snapshot.update(more)
        asyncio.run(target.resume_from_snapshot(snapshot))
        return target

    def text(role: str, body: str, **fields: Any) -> Message:
        return Message(role=role, content_blocks=[TextBlock(text=body)], **fields)

    class Tagged(Message):
        tag: str = "t"

    a = text("user", "hello", metadata={"k": 1})
    b = text("assistant", "answer")
    rich = Message(
        role="assistant",
        content_blocks=[
            TextBlock(text="calling"),
            ToolUseBlock(tool_call_id="c1", name="read", arguments_json='{"path": "/x", "n": [1, 2]}'),
        ],
        metadata={"nested": {"deep": [1, {"x": None}]}, "big": 2**70},
    )
    result = Message(
        role="user",
        content_blocks=[ToolResultBlock(tool_call_id="c1", content="ok", is_error=False, metadata={"m": 2**65})],
    )
    out: dict = {}
    out["one message: history"] = answer(lambda: [m.model_dump(exclude={"created_at"}) for m in resumed([a]).history])
    out["one message: snapshot"] = answer(lambda: _stripped(resumed([a]).snapshot())["history"])
    out["one message: identity"] = answer(lambda: (lambda e: e.history[0] is a)(resumed([a])))
    out["one message: equal"] = answer(lambda: resumed([a]).history[0] == a)
    out["two: order and identity"] = answer(lambda: (lambda e: [e.history[0] is a, e.history[1] is b])(resumed([a, b])))
    out["rich: snapshot"] = answer(lambda: _stripped(resumed([rich, result]).snapshot())["history"])
    out["rich: identity"] = answer(lambda: (lambda e: [e.history[0] is rich, e.history[1] is result])(resumed([rich, result])))
    out["rich: blocks"] = answer(lambda: [type(x).__name__ for x in resumed([rich, result]).history[0].content_blocks])
    out["mixed: dict and message"] = answer(
        lambda: _stripped(resumed([a.model_dump(), b, rich.model_dump(), result]).snapshot())["history"])
    out["mixed: identity"] = answer(
        lambda: (lambda e: [e.history[0] is a, e.history[1] is b])(resumed([a.model_dump(), b])))
    out["empty history"] = answer(lambda: len(resumed([]).history))
    out["tuple of messages"] = answer(lambda: len(resumed((a, b)).history))
    out["set later: edited in place"] = answer(lambda: _edited_after(resumed, text("user", "edit", metadata={"k": 1})))
    out["edited before resume"] = answer(lambda: _stripped(resumed([_with(text("user", "pre"), "pre", 5)]).snapshot())["history"])
    out["same message twice"] = answer(lambda: (lambda e: [len(e.history), e.history[0] is e.history[1]])(resumed([a, a])))
    out["subclass: field"] = answer(lambda: resumed([Tagged(role="user", content_blocks=[TextBlock(text="s")], tag="x")]).history[0].tag)
    out["subclass: identity"] = answer(lambda: (lambda m: resumed([m]).history[0] is m)(Tagged(role="user", tag="x")))
    out["subclass: type"] = answer(lambda: type(resumed([Tagged(role="user", tag="x")]).history[0]).__name__)
    out["constructed past validation"] = answer(
        lambda: _stripped(resumed([Message.model_construct(role=MessageRole.user, content_blocks=[], metadata={"c": 1})]).snapshot())["history"])
    out["big integer metadata"] = answer(lambda: [m.metadata for m in resumed([rich]).history])
    out["persisted marker"] = answer(lambda: len(resumed([a, b]).persisted_history_marker or ()))
    out["failed resume leaves the engine"] = answer(lambda: _failed(engine, a))
    out["a stranger: namespace"] = answer(lambda: resumed([SimpleNamespace(role="user", content_blocks=[])]))
    out["a stranger: str"] = answer(lambda: resumed(["hello"]))
    out["a stranger: int"] = answer(lambda: resumed([1]))
    out["a stranger: None"] = answer(lambda: resumed([None]))
    out["a stranger: bytes"] = answer(lambda: resumed([b"x"]))
    out["a stranger: list"] = answer(lambda: resumed([[a]]))
    out["a stranger: object after a message"] = answer(lambda: resumed([a, object()]))
    out["a message of another model"] = answer(lambda: resumed([TextBlock(text="t")]))
    out["a message in a dict"] = answer(lambda: resumed([{"role": "user", "content_blocks": [], "metadata": {"m": a}}]))
    out["from the snapshot of another engine"] = answer(lambda: _stripped(resumed(resumed([a, b]).history).snapshot())["history"])
    out["from a list of the history"] = answer(lambda: (lambda e: len(resumed(list(e.history)).history))(resumed([a, b])))
    out["python dump: created_at"] = answer(lambda: [m.created_at == x.created_at for m, x in zip(resumed([a.model_dump(), b.model_dump()]).history, (a, b))])
    naive = a.model_dump() | {"created_at": datetime.datetime(2026, 3, 4, 5, 6, 7, 891011)}
    zoned = a.model_dump() | {"created_at": datetime.datetime(2026, 3, 4, 5, 6, 7, 891011, tzinfo=datetime.timezone(datetime.timedelta(hours=3)))}
    out["python dump: naive created_at"] = answer(lambda: resumed([naive]).history[0].created_at.isoformat())
    out["python dump: zoned created_at"] = answer(lambda: resumed([zoned]).history[0].created_at.isoformat())
    out["python dump: zoned snapshot"] = answer(lambda: resumed([zoned]).snapshot()["history"][0]["created_at"])
    out["python dump: bytes in an image"] = answer(
        lambda: _stripped(resumed([Message(role="user", content_blocks=[ToolResultBlock(
            tool_call_id="c", content="x", images=[{"data": b"\x00\x01", "mime_type": "image/png"}])]).model_dump()]).snapshot())["history"])
    out["python dump: tuple in metadata"] = answer(lambda: resumed([a.model_dump() | {"metadata": {"t": (1, 2)}}]).history[0].metadata)
    out["python dump: the whole history"] = answer(lambda: _stripped(resumed([m.model_dump() for m in (rich, result, a)]).snapshot())["history"])
    out["an old version keeps the messages"] = answer(lambda: _old(engine, [a, b]))
    out["turn count and state untouched"] = answer(lambda: (lambda e: [e.turn_count, str(e.state)])(resumed([a, b])))
    return out


def _old(make: Callable[[], Any], history: list) -> Any:
    target = make()
    snapshot = copy.deepcopy(target.snapshot())
    snapshot["history"] = history
    snapshot["schema_version"] = 10
    asyncio.run(target.resume_from_snapshot(snapshot))
    return [_stripped(target.snapshot())["history"], [m is h for m, h in zip(target.history, history, strict=True)]]


def _with(message: Any, key: str, value: Any) -> Any:
    message.metadata[key] = value
    return message


def _edited_after(resumed: Callable[..., Any], message: Any) -> Any:
    target = resumed([message])
    message.metadata["later"] = 2
    return [target.history[0].metadata, _stripped(target.snapshot())["history"][0]["metadata"]]


def _failed(make: Callable[[], Any], good: Any) -> Any:
    target = make()
    snapshot = copy.deepcopy(target.snapshot())
    snapshot["history"] = [good, "not a message"]
    try:
        asyncio.run(target.resume_from_snapshot(snapshot))
    except Exception as error:  # noqa: BLE001
        return [type(error).__name__, len(target.history)]
    return ["resumed", len(target.history)]


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
