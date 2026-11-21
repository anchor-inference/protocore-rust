# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A list a host assigns to ``engine._steer_queue`` / ``_follow_up_queue``: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_engine_surface_queue_alias.py`` runs it on the
reference interpreter and on the wheel and compares.

On the pin the list a host assigns is the queue: what the host appends to it
afterwards - between turns or while a turn runs - is what the turn places,
until the turn assigns the queue afresh and the host's list is the old one.
Each case answers what a host sees: the attribute and its identity with the
list, the list's items, what the turn placed into the history, a snapshot, a
re-arm, and every warning written on the way.
"""
from __future__ import annotations

import asyncio
import json
import sys
import warnings
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def engine(responses: int = 1) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
                                                  InMemoryLLMProvider, InMemorySkillStore, InMemoryToolRegistry)

    llm = InMemoryLLMProvider()
    for index in range(responses):
        llm.queue_response(text=f"answer {index}")
    return QueryEngine(
        config=QueryEngineConfig(run_id="run-1", tenant_id="t", account_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=65_536, steer_follow_up_enabled=True)),
        llm_provider=llm, tool_registry=InMemoryToolRegistry(), event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore(),
    )


def item(kind: str, item_id: str, text: str) -> dict:
    from protocore.runtime import live_control

    return live_control.new_queued_prompt(kind, text, item_id=item_id).to_dict()


def texts(e: Any) -> list[str]:
    return [m.text for m in e.history]


async def run(e: Any, during: Callable[[], None] | None = None) -> list[str]:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    kinds: list[str] = []
    async for event in e.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])):
        kinds.append(str(getattr(event, "type", "")))
        if during is not None:
            during()
            during = None
    return kinds


def case(out: dict, name: str, body: Callable[[], Any]) -> None:
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        try:
            answer: dict = {"value": body()}
        except Exception as error:  # noqa: BLE001 - the answer is the error
            answer = {"raised": type(error).__name__}
    answer["warned"] = sorted({w.category.__name__ for w in caught
                               if not issubclass(w.category, (RuntimeWarning, DeprecationWarning))})
    out[name] = answer


def ask() -> dict:
    from protocore.runtime import live_control

    out: dict = {}

    def appended_after_assignment() -> Any:
        e = engine()
        q = [{"id": "a", "text": "one"}]
        e._steer_queue = q
        q.append({"id": "b", "text": "two"})
        f: list = []
        e._follow_up_queue = f
        f.append({"id": "x", "text": "three"})
        return {"steer is q": e._steer_queue is q, "steer": list(e._steer_queue),
                "follow is f": e._follow_up_queue is f, "follow": list(e._follow_up_queue),
                "queued": [item.id for item in live_control.queued_items(e)]}
    case(out, "appended after assignment", appended_after_assignment)

    def changed_in_place() -> Any:
        e = engine()
        q = [{"id": "a", "text": "one"}, {"id": "b", "text": "two"}]
        e._steer_queue = q
        q.pop(0)
        q.insert(0, {"id": "c", "text": "zero"})
        q[1] = {"id": "d", "text": "four"}
        return {"queued": [item.id for item in live_control.queued_items(e)], "is q": e._steer_queue is q}
    case(out, "changed in place", changed_in_place)

    def engine_assigns_afresh() -> Any:
        e = engine()
        q = [{"id": "a", "text": "one"}]
        e._steer_queue = q
        live_control.queue_input(e, "steer", "two")
        now = e._steer_queue
        q.append({"id": "late", "text": "late"})
        return {"is q": now is q, "q": [item["id"] if isinstance(item, dict) else item for item in q],
                "now": [item["text"] for item in now],
                "queued": [item.text for item in live_control.queued_items(e)]}
    case(out, "the engine assigns the queue afresh", engine_assigns_afresh)

    def withdrawn() -> Any:
        e = engine()
        q = [{"id": "a", "text": "one"}, {"id": "b", "text": "two"}]
        e._steer_queue = q
        taken = live_control.withdraw_queued(e, "a")
        return {"taken": taken, "is q": e._steer_queue is q, "q": [item["id"] for item in q],
                "now": [item["id"] for item in e._steer_queue]}
    case(out, "withdrawn", withdrawn)

    def snapshot() -> Any:
        e = engine()
        q: list = []
        e._steer_queue = q
        q.append({"id": "a", "text": "one"})
        snap = e.snapshot()
        return {"steer_queue": snap.get("steer_queue") if isinstance(snap, dict) else
                getattr(snap, "steer_queue", None)}
    case(out, "a snapshot carries what was appended", snapshot)

    def placed_by_the_turn() -> Any:
        e = engine(responses=2)
        q: list = []
        e._follow_up_queue = q
        q.append(item("follow_up", "f1", "and then?"))
        asyncio.run(run(e))
        return {"history": texts(e), "q": [item["id"] for item in q], "is q": e._follow_up_queue is q,
                "now": list(e._follow_up_queue)}
    case(out, "placed by the turn", placed_by_the_turn)

    def appended_while_the_turn_runs() -> Any:
        e = engine(responses=2)
        q: list = []
        e._follow_up_queue = q
        asyncio.run(run(e, lambda: q.append(item("follow_up", "f2", "one more"))))
        return {"history": texts(e), "q": [item["id"] for item in q], "is q": e._follow_up_queue is q}
    case(out, "appended while the turn runs", appended_while_the_turn_runs)

    def kept_across_turns() -> Any:
        e = engine(responses=3)
        q: list = []
        e._steer_queue = q
        asyncio.run(run(e))
        same = e._steer_queue is q
        e.rearm()
        rearmed = e._steer_queue is q
        q.append(item("steer", "s1", "look left"))
        asyncio.run(run(e))
        return {"same after an empty turn": same, "same after a re-arm": rearmed, "history": texts(e), "q": [item["id"] for item in q],
                "is q": e._steer_queue is q}
    case(out, "kept across turns", kept_across_turns)

    def assigned_back() -> Any:
        e = engine()
        q = [{"id": "a", "text": "one"}]
        e._steer_queue = q
        e._steer_queue = q
        q.append({"id": "b", "text": "two"})
        r = [{"id": "z", "text": "other"}]
        e._steer_queue = r
        q.append({"id": "c", "text": "three"})
        return {"is r": e._steer_queue is r, "queued": [item.id for item in live_control.queued_items(e)],
                "q": [item["id"] for item in q]}
    case(out, "assigned back and replaced", assigned_back)

    return out


if __name__ == "__main__":
    print(json.dumps(ask(), sort_keys=True, default=str))
