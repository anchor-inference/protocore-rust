# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The order of the keys of a dictionary a model hands out, moved in place: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_map_order.py`` runs it on the reference
interpreter and on the wheel and compares.

A dictionary of a model (a message's ``metadata``, a block's, an image's, a
reasoning item, a record's) is the host's to change in place: the same keys
moved (``d["a"] = d.pop("a")``) are the same data in another order, and a dump
lists them as the dictionary holds them. Each case builds the model, reads the
dictionary (so the model hands it out), moves its keys, and asks for every
dump of the model, the history of an engine that holds the message, and the
request's JSON.
"""
from __future__ import annotations

import json
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def moved(target: dict) -> None:
    """Every key of ``target`` moves: the last first, a nested dictionary the same."""
    items = list(target.items())
    target.clear()
    target.update(reversed(items))
    for value in target.values():
        if isinstance(value, dict):
            moved(value)


def one_moved(target: dict) -> None:
    first = next(iter(target))
    target[first] = target.pop(first)


def orders(value: Any) -> Any:
    """The keys of every dictionary of a dump, in order, nested ones in place."""
    if isinstance(value, dict):
        return [[list(value)], {key: orders(item) for key, item in value.items() if isinstance(item, (dict, list, tuple))}]
    if isinstance(value, (list, tuple)):
        return [orders(item) for item in value]
    return None


def data() -> dict:
    return {"a": 1, "b": "x", "c": [1, 2], "n": {"p": 1, "q": 2, "r": 3}}


def main() -> dict:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import (
        Event, Message, MessageRole, Session, TextBlock, ToolCall, ToolResult, ToolResultBlock, ToolResultImage,
    )
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider, InMemorySkillStore,
        InMemoryToolRegistry,
    )

    def engine_of(history: list) -> Any:
        engine = QueryEngine(
            config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                     rc=LoopConstants(model_context_window=1_000_000)),
            llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
            event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
            skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())
        engine.history = history
        return engine

    def message(name: str = "metadata") -> Message:
        if name == "a reasoning item":
            return Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="t")],
                           reasoning_items=[data(), data()], metadata=data())
        image = ToolResultImage(blob_ref="b", mime_type="image/png", metadata=data())
        block = ToolResultBlock(tool_call_id="t", content="c", metadata=data(), images=[image])
        return Message(role=MessageRole.tool, content_blocks=[block], metadata=data())

    #: where a case finds the dictionary it moves in a message
    where: dict[str, Callable[[Message], dict]] = {
        "metadata": lambda m: m.metadata,
        "a reasoning item": lambda m: m.reasoning_items[1],
        "a block's metadata": lambda m: m.content_blocks[0].metadata,
        "an image's metadata": lambda m: m.content_blocks[0].images[0].metadata,
    }
    how = {"every key": moved, "one key": one_moved}

    def dumps(item: Any, path: Callable[[Any], Any]) -> dict:
        found = {"model_dump": orders(path(item.model_dump())),
                 "json mode": orders(path(item.model_dump(mode="json"))),
                 "model_dump_json": orders(path(json.loads(item.model_dump_json()))),
                 "model_copy": orders(path(item.model_copy().model_dump()))}
        return found

    out: dict[str, Any] = {}
    paths: dict[str, Callable[[dict], Any]] = {
        "metadata": lambda d: d["metadata"],
        "a reasoning item": lambda d: d["reasoning_items"][1],
        "a block's metadata": lambda d: d["content_blocks"][0]["metadata"],
        "an image's metadata": lambda d: d["content_blocks"][0]["images"][0]["metadata"],
    }
    for name, find in where.items():
        for label, move in how.items():
            item = message(name)
            find(item)
            move(find(item))
            case = f"message {name}, {label}"
            out[case] = dumps(item, paths[name])
            # the history of an engine that is given the message after it was changed
            out[case]["snapshot"] = orders(paths[name](engine_of([item]).snapshot()["history"][0]))

    # a message held by an engine, the dictionary moved after the engine saw it
    for name, find in where.items():
        for label, move in how.items():
            item = message(name)
            engine = engine_of([item])
            for _ in range(3):
                engine.snapshot()
                find(engine.history[0])
            move(find(engine.history[0]))
            case = f"engine history {name}, {label}"
            out[case] = {"snapshot": orders(paths[name](engine.snapshot()["history"][0])),
                         "again": orders(paths[name](engine.snapshot()["history"][0])),
                         "dump": orders(paths[name](engine.history[0].model_dump()))}

    # the models that hold a dictionary and no message
    holders = {
        "ToolResult metadata": (lambda: ToolResult(tool_call_id="t", content="c", metadata=data()), lambda x: x.metadata,
                                lambda d: d["metadata"]),
        "ToolResult ui_payload": (lambda: ToolResult(tool_call_id="t", content="c", ui_payload=data()),
                                  lambda x: x.ui_payload, lambda d: d["ui_payload"]),
        "ToolCall arguments": (lambda: ToolCall(name="n", arguments=data()), lambda x: x.arguments,
                               lambda d: d["arguments"]),
        "Session metadata": (lambda: Session(id="i", tenant_id="t", metadata=data()), lambda x: x.metadata,
                             lambda d: d["metadata"]),
        "Event payload": (lambda: Event(run_id="r", name="n", payload=data()), lambda x: x.payload,
                          lambda d: d["payload"]),
    }
    for name, (build, find, path) in holders.items():
        for label, move in how.items():
            item = build()
            find(item)
            move(find(item))
            out[f"{name}, {label}"] = dumps(item, path)
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
