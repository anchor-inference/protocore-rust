# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An integer past 64 bits in a ``dict[str, Any]`` field: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_big_integers.py`` runs it on the reference
interpreter and on the wheel and compares.

``Message.metadata`` and a tool call's ``arguments`` hold Python integers of
any size on the pin; its dumps, JSON text, copies and snapshots write them as
they are, and ``resume_from_snapshot`` takes them back.
"""
from __future__ import annotations

import asyncio
import copy
import json
import re
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

BIG = 2**70
DATA = {"n": BIG, "list": [BIG, -BIG, 1, 2**64, -(2**63) - 1], "nest": {"k": 2**64, "plain": 5}, "edge": 2**63,
        "edge u64": 2**64 - 1, "text": "x" * 25, "digits": "1" * 30}


def answer(read: Callable[[], Any]) -> Any:
    try:
        value = read()
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__, "message": str(error).split("\n")[0][:160]}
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


def _text(text: str) -> Any:
    return re.sub(r'"created_at":"[^"]*"', '"created_at":"T"', text)


def main() -> dict:
    from protocore.contracts.llm import LLMResponse
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import Message
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    out: dict = {}
    made = Message(role="user", content_blocks=[{"kind": "text", "text": "x"}], metadata=copy.deepcopy(DATA))
    out["read"] = answer(lambda: made.metadata)
    out["dump"] = answer(lambda: made.model_dump(exclude={"created_at"})["metadata"])
    out["dump json mode"] = answer(lambda: made.model_dump(mode="json", exclude={"created_at"})["metadata"])
    out["dump exclude_unset"] = answer(lambda: made.model_dump(exclude_unset=True)["metadata"])
    out["dump include"] = answer(lambda: made.model_dump(include={"metadata"}))
    out["dump_json"] = answer(lambda: _text(made.model_dump_json(exclude={"created_at"})))
    out["dump_json indent"] = answer(lambda: _text(made.model_dump_json(exclude={"created_at"}, indent=2)))
    out["dump_json ensure_ascii"] = answer(lambda: _text(made.model_dump_json(exclude={"created_at"}, ensure_ascii=True)))
    out["dump_json include"] = answer(lambda: made.model_dump_json(include={"metadata"}))
    out["json round trip"] = answer(lambda: Message.model_validate_json(made.model_dump_json()).metadata)
    out["dump round trip"] = answer(lambda: Message.model_validate(made.model_dump()).metadata)
    out["json mode round trip"] = answer(lambda: Message.model_validate(made.model_dump(mode="json")).metadata)
    out["copy"] = answer(lambda: made.model_copy().metadata)
    out["copy update"] = answer(lambda: made.model_copy(update={"metadata": {"n": BIG}}).metadata)
    out["deepcopy"] = answer(lambda: copy.deepcopy(made).metadata)
    out["copy dump"] = answer(lambda: made.model_copy().model_dump(exclude={"created_at"})["metadata"])
    out["deepcopy dump json"] = answer(lambda: _text(copy.deepcopy(made).model_dump_json(exclude={"created_at"})))
    out["eq"] = answer(lambda: made == made.model_copy())
    out["eq other"] = answer(lambda: made == Message(role="user", content_blocks=[{"kind": "text", "text": "x"}],
                                                      metadata={**DATA, "n": BIG + 1}))
    out["validate"] = answer(lambda: Message.model_validate({"role": "user", "metadata": DATA}).metadata)
    out["validate dump"] = answer(lambda: Message.model_validate({"role": "user", "metadata": DATA})
                                  .model_dump(exclude={"created_at"})["metadata"])
    text = '{"role":"user","metadata":' + json.dumps(DATA) + "}"
    out["validate_json"] = answer(lambda: Message.model_validate_json(text).metadata)
    out["validate_json dump"] = answer(lambda: Message.model_validate_json(text)
                                       .model_dump(exclude={"created_at"})["metadata"])
    out["validate_json negative"] = answer(lambda: Message.model_validate_json('{"role":"user","metadata":{"n":-%d}}' % BIG).metadata)
    out["validate_json float stays"] = answer(
        lambda: Message.model_validate_json('{"role":"user","metadata":{"n":1.5e30,"m":12345678901234567890123.0}}').metadata)
    out["construct dump"] = answer(lambda: Message.model_construct(role="user", metadata={"n": BIG})
                                   .model_dump(exclude={"created_at"})["metadata"])
    out["setattr-free dump after read"] = answer(lambda: (made.metadata, made.model_dump(exclude={"created_at"})["metadata"])[1])
    out["a huge one"] = answer(lambda: Message(role="user", metadata={"n": 10**400}).model_dump()["metadata"]["n"] == 10**400)
    out["huge json"] = answer(lambda: len(Message(role="user", metadata={"n": 10**400}).model_dump_json()) > 400)
    out["not big stays a float"] = answer(lambda: Message(role="user", metadata={"f": 1e30}).model_dump()["metadata"])
    out["pickle"] = answer(lambda: __import__("pickle").loads(__import__("pickle").dumps(made)).metadata)
    out["json schema free"] = answer(lambda: sorted(Message.model_validate(made.model_dump()).model_fields_set))

    def engine() -> QueryEngine:
        return QueryEngine(
            config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                     rc=LoopConstants(model_context_window=65536)),
            llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
            event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
            skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())

    def history_of(snapshot: dict) -> Any:
        return [m["metadata"] for m in snapshot["history"]]

    def resumed(history: list) -> QueryEngine:
        target = engine()
        snapshot = copy.deepcopy(target.snapshot())
        snapshot["history"] = history
        asyncio.run(target.resume_from_snapshot(snapshot))
        return target

    item = {"role": "user", "content_blocks": [{"kind": "text", "text": "x"}], "metadata": copy.deepcopy(DATA)}
    out["resume history"] = answer(lambda: [m.metadata for m in resumed([item]).history])
    out["resume snapshot"] = answer(lambda: history_of(resumed([item]).snapshot()))
    out["resume snapshot twice"] = answer(lambda: history_of(resumed(resumed([item]).snapshot()["history"]).snapshot()))
    out["resume dump"] = answer(lambda: resumed([item]).history[0].model_dump(exclude={"created_at"})["metadata"])
    out["resume dump json"] = answer(lambda: _text(resumed([item]).history[0].model_dump_json(exclude={"created_at"})))
    out["resume json text"] = answer(lambda: json.dumps(resumed([item]).snapshot()["history"][0]["metadata"], sort_keys=True))
    out["snapshot keeps a set history"] = answer(lambda: _snapshot_after_set(engine(), made))
    return out


def _snapshot_after_set(target: Any, message: Any) -> Any:
    target.history = [message]
    return [m["metadata"] for m in target.snapshot()["history"]]


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
