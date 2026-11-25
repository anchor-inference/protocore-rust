# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""How deep a value may nest in a field of a model, and what each way of using the model makes of it: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_nesting_limits.py`` runs it on the reference
interpreter and on the wheel and compares.

A case is ``<model>.<field> <kind> <depth> <operation>``: ``d`` is a value of
nested mappings, ``l`` a mapping around nested lists, ``depth`` the number of
containers; the operations are the constructor, ``model_validate``,
``model_validate_json`` (``str`` and ``bytes``), ``model_dump`` (both modes),
``model_dump_json``, ``model_copy`` (shallow and deep), ``copy.deepcopy``, ``==``,
``repr`` and the round trips of the dumps. The depths avoid the few levels around
the interpreter's recursion limit, where ``copy.deepcopy`` gives up.
"""
from __future__ import annotations

import asyncio
import copy
import json
import re
import sys
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1 and not sys.argv[1].startswith("--"):
    sys.path.insert(0, sys.argv[1])

DEPTHS = (1, 100, 127, 128, 129, 150, 190, 198, 199, 200, 201, 202, 250, 252, 253, 254, 255, 256, 257, 300, 400, 1000)
MARK = "@@DEEP@@"


def paths() -> dict[str, tuple[type, Any]]:
    from protocore.contracts import types as T

    return {
        "Message.metadata": (T.Message, lambda v: dict(role="user", metadata=v)),
        # A key the model does not declare is ignored by the reference whatever it holds.
        "Message.unknown key": (T.Message, lambda v: dict(role="user", zzz=v)),
        "ToolUseBlock.arguments_json": (T.ToolUseBlock, lambda v: dict(tool_call_id="1", name="n", arguments_json=v)),
        "Message.tool_use.arguments_json": (T.Message, lambda v: dict(role="assistant", content_blocks=[
            {"kind": "tool_use", "tool_call_id": "1", "name": "n", "arguments_json": v}])),
        "Message.reasoning_items": (T.Message, lambda v: dict(role="assistant", reasoning_items=[v])),
        "ToolCall.arguments": (T.ToolCall, lambda v: dict(id="1", name="n", arguments=v)),
        "ToolResultBlock.metadata": (T.ToolResultBlock, lambda v: dict(tool_call_id="1", content="x", metadata=v)),
        "ToolResult.metadata": (T.ToolResult, lambda v: dict(tool_call_id="1", content="x", metadata=v)),
        "ToolResult.ui_payload": (T.ToolResult, lambda v: dict(tool_call_id="1", content="x", ui_payload=v)),
        "Event.payload": (T.Event, lambda v: dict(run_id="r", name="n", payload=v)),
        "Session.metadata": (T.Session, lambda v: dict(id="s", tenant_id="t", metadata=v)),
        "SubagentResult.metadata": (T.SubagentResult, lambda v: dict(subagent_id="s", parent_run_id="p", output="o", success=True, metadata=v)),
        "ToolParameterSchema.properties": (T.ToolParameterSchema, lambda v: dict(properties=v)),
    }


def value(depth: int, kind: str) -> Any:
    x: Any = 1
    if kind == "d":
        for _ in range(depth):
            x = {"a": x}
        return x
    for _ in range(depth - 1):
        x = [x]
    return {"a": x}


def text_of(depth: int, kind: str) -> str:
    if kind == "d":
        return '{"a":' * depth + "1" + "}" * depth
    return '{"a":' + "[" * (depth - 1) + "1" + "]" * (depth - 1) + "}"


def category(call: Any) -> str:
    try:
        call()
    except RecursionError:
        return "RecursionError"
    except BaseException as error:  # noqa: BLE001 - the answer is the error
        if hasattr(error, "errors"):
            # Not ``str(error)``: it prints the input value, and the interpreter's own ``repr`` of a list nested 10 000
            # deep needs more than the 2 MiB of a thread's stack on 3.13 (its limit on C recursion is a count, not
            # the stack): the probe, not the model, would end the process, as it ends the pin's.
            try:
                errors = error.errors(include_url=False, include_input=False)
                line = errors[0]
                text = f"{len(errors)}x {line['type']} {line['msg']} {line.get('ctx', '')}"
            except Exception:  # noqa: BLE001
                text = "a validation error"
        else:
            text = str(error).split("\n")[0]
        text = re.sub(r"gave up at \S+", "gave up at P", text)
        text = re.sub(r"(line \d+ column )\d+", r"\1N", text)
        text = re.sub(r"\d+ validation errors?", "V", text)
        return type(error).__name__ + ": " + re.sub(r"\s+", " ", text)[:200]
    return "ok"


def operations(cls: type, make: Any, depth: int, kind: str, as_text: bool = False, with_repr: bool = True) -> dict[str, str]:
    """``as_text``: the field holds the nesting as the JSON text of a ``str`` (``arguments_json``). ``with_repr``: ask
    ``repr`` too, which the interpreter does on the thread's stack itself (see ``test_types_nesting_stack.py``)."""
    def given() -> Any:
        return text_of(depth, kind) if as_text else value(depth, kind)

    deep = json.dumps(text_of(depth, kind)) if as_text else text_of(depth, kind)
    text = json.dumps(make(MARK)).replace(json.dumps(MARK), deep)
    out: dict[str, str] = {}
    built: list[Any] = []
    out["ctor"] = category(lambda: built.append(cls(**make(given()))))
    out["validate"] = category(lambda: cls.model_validate(make(given())))
    out["validate_json"] = category(lambda: cls.model_validate_json(text))
    out["validate_json_bytes"] = category(lambda: cls.model_validate_json(text.encode()))
    if built:
        m = built[0]
        out["dump"] = category(m.model_dump)
        out["dump_json_mode"] = category(lambda: m.model_dump(mode="json"))
        out["dump_json"] = category(m.model_dump_json)
        out["copy"] = category(m.model_copy)
        out["copy_deep"] = category(lambda: m.model_copy(deep=True))
        out["deepcopy"] = category(lambda: copy.deepcopy(m))
        out["eq"] = category(lambda: m == m.model_copy())
        if with_repr:
            out["repr"] = category(lambda: repr(m)[:10])
        out["roundtrip_json"] = category(lambda: cls.model_validate_json(m.model_dump_json()))
        out["roundtrip_dict"] = category(lambda: cls.model_validate(m.model_dump()))
    return out


def snapshot_cases(depths: tuple[int, ...] = (1, 100, 150, 190, 199, 200, 201, 255, 256, 300, 1000)) -> dict[str, Any]:
    """A snapshot with a message of deep metadata or arguments in its history: resumed, and written again."""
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

    def engine() -> QueryEngine:
        return QueryEngine(
            config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                     rc=LoopConstants(model_context_window=65536)),
            llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
            event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
            skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())

    base = engine().snapshot()

    def depth_of(x: Any) -> int:
        n = 0
        while isinstance(x, (dict, list)):
            x = x.get("a") if isinstance(x, dict) else (x[0] if x else None)
            n += 1
        return n

    def message(**fields: Any) -> dict:
        return {"role": "user", "content_blocks": [{"kind": "text", "text": "x"}], "metadata": {}, **fields}

    def resume(history: list) -> Any:
        snapshot = copy.deepcopy(base)
        snapshot["history"] = history
        target = engine()
        try:
            asyncio.run(target.resume_from_snapshot(snapshot))
        except Exception as error:  # noqa: BLE001
            return category(lambda: (_ for _ in ()).throw(error))
        taken = target.snapshot()
        h = taken["history"][0] if taken["history"] else {}
        return {"ok": True, "history": len(taken["history"]),
                "metadata depth": depth_of(h.get("metadata")),
                "arguments_json": len((h.get("content_blocks") or [{}])[0].get("arguments_json") or ""),
                "written": category(lambda: json.dumps(taken)),
                "again": category(lambda: asyncio.run(engine().resume_from_snapshot(json.loads(json.dumps(taken)))))}

    out: dict[str, Any] = {}
    for depth in depths:
        out[f"snapshot history arguments_json {depth}"] = resume([message(
            role="assistant", content_blocks=[{"kind": "tool_use", "tool_call_id": "i", "name": "n", "arguments_json": text_of(depth, "d")}])])
        out[f"snapshot history metadata {depth}"] = resume([message(metadata=value(depth, "d"))])
        out[f"snapshot history metadata lists {depth}"] = resume([message(metadata=value(depth, "l"))])
    return out


def stack(depth: int, without: tuple[str, ...] = ()) -> dict:
    """The same questions of one depth, far past what any reader walks: what must not take the process down.
    ``without``: the cases of these fields are not asked (``--without``)."""
    out: dict[str, Any] = {}
    for name, (cls, make) in paths().items():
        if name in without:
            continue
        for kind in ("d", "l"):
            for op, answer in operations(cls, make, depth, kind, name.endswith("arguments_json"), with_repr=False).items():
                out[f"{name} {kind} {depth} {op}"] = answer
    out.update(snapshot_cases((depth,)))
    return out


def main() -> dict:
    out: dict[str, Any] = {}
    for name, (cls, make) in paths().items():
        for kind in ("d", "l"):
            for depth in DEPTHS:
                for op, answer in operations(cls, make, depth, kind, name.endswith("arguments_json")).items():
                    out[f"{name} {kind} {depth} {op}"] = answer
    out.update(snapshot_cases())
    return out


def one(name: str, kind: str, depth: int, op: str) -> str:
    """One operation of one case, alone in the process: the model is built by its constructor, then ``op`` is asked.
    Where a case ends the process, this names the operation."""
    cls, make = paths()[name]
    as_text = name.endswith("arguments_json")
    deep = json.dumps(text_of(depth, kind)) if as_text else text_of(depth, kind)
    text = json.dumps(make(MARK)).replace(json.dumps(MARK), deep)

    def given() -> Any:
        return text_of(depth, kind) if as_text else value(depth, kind)

    built: list[Any] = []
    first = category(lambda: built.append(cls(**make(given()))))
    if op == "ctor":
        return first
    if op == "validate":
        return category(lambda: cls.model_validate(make(given())))
    if op == "validate_json":
        return category(lambda: cls.model_validate_json(text))
    if not built:
        return "no instance: " + first
    m = built[0]
    asked = {"dump": m.model_dump, "dump_json_mode": lambda: m.model_dump(mode="json"), "dump_json": m.model_dump_json,
             "copy": m.model_copy, "copy_deep": lambda: m.model_copy(deep=True), "deepcopy": lambda: copy.deepcopy(m),
             "eq": lambda: m == m.model_copy(), "repr": lambda: repr(m)[:10]}
    return category(asked[op])


def in_a_thread(kilobytes: int, call: Any) -> Any:
    """``call()`` in a thread whose stack is ``kilobytes`` KiB (a thread pool's worker may have a small one)."""
    import threading

    threading.stack_size(kilobytes * 1024)
    box: list = []
    worker = threading.Thread(target=lambda: box.append(call()))
    worker.start()
    worker.join()
    return box[0]


if __name__ == "__main__":
    if "--one" in sys.argv:
        # --one <name> <kind> <depth> <op> [--thread-stack-kb N]: the answer of one operation, alone in the process.
        name, kind, depth, op = sys.argv[sys.argv.index("--one") + 1:][:4]
        kb = int(sys.argv[sys.argv.index("--thread-stack-kb") + 1]) if "--thread-stack-kb" in sys.argv else 0
        print(in_a_thread(kb, lambda: one(name, kind, int(depth), op)) if kb else one(name, kind, int(depth), op))
    elif "--stack" in sys.argv:
        asked = int(sys.argv[sys.argv.index("--stack") + 1])
        # --without <field>[,<field>...]: the cases of these fields are left out (the caller asks them alone, elsewhere).
        left_out = tuple(sys.argv[sys.argv.index("--without") + 1].split(",")) if "--without" in sys.argv else ()
        if "--thread-stack-kb" in sys.argv:
            # A host thread with a stack of its own size, as a thread pool's worker may have.
            import threading

            threading.stack_size(int(sys.argv[sys.argv.index("--thread-stack-kb") + 1]) * 1024)
            box: list[dict] = []
            worker = threading.Thread(target=lambda: box.append(stack(asked, left_out)))
            worker.start()
            worker.join()
            print(json.dumps(box[0], sort_keys=True))
        else:
            print(json.dumps(stack(asked, left_out), sort_keys=True))
    else:
        print(json.dumps(main(), sort_keys=True))
