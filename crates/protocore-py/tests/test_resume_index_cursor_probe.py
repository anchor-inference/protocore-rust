# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Every snapshot field that points into a list, at the edges of its list.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object per line: the field, the list's length,
the value, what the resume did, and what the next steps that read the field
did. Collected by pytest it asks nothing; ``test_resume_index_cursor.py`` runs
it on both and compares line by line.

The fields are the ones that index or position into a list the engine holds:

* ``tool_precondition_index`` into ``config.tool_preconditions``, read by the
  turn, by the admission of a tool result the caller brings, and by the
  module's own functions;
* ``compact_checkpoint.retained_from_index`` into the history, read by
  ``apply_checkpoint`` for the next request;
* ``prompt_anchor.prefix_length`` into the history, read by the next
  estimate of the prompt;
* ``provider_chain_advances`` into the chain's rungs;
* ``lanes[].cursor`` into the history, restored and written back.
"""
from __future__ import annotations

import asyncio
import copy
import json
import sys
from typing import Any

# Each value is `(label, function of the list's length)`.
RELATIVE: dict[str, Any] = {
    "-1": lambda n: -1,
    "-100": lambda n: -100,
    "-len": lambda n: -n,
    "-len-1": lambda n: -n - 1,
    "0": lambda n: 0,
    "len-1": lambda n: n - 1,
    "len": lambda n: n,
    "len+1": lambda n: n + 1,
    "2**53-1": lambda n: 2**53 - 1,
    "2**53": lambda n: 2**53,
    "2**62": lambda n: 2**62,
}


def _parts() -> dict[str, Any]:
    from protocore.contracts import runtime_constants, types
    from protocore.runtime import query_engine
    from protocore.tests_support import adapters

    return {
        "LoopConstants": runtime_constants.LoopConstants,
        "ToolPrecondition": types.ToolPrecondition,
        "QueryEngine": query_engine.QueryEngine,
        "QueryEngineConfig": query_engine.QueryEngineConfig,
        "InMemoryBlobStore": adapters.InMemoryBlobStore,
        "InMemoryEventStream": adapters.InMemoryEventStream,
        "InMemoryHookManager": adapters.InMemoryHookManager,
        "InMemoryLLMProvider": adapters.InMemoryLLMProvider,
        "InMemorySkillStore": adapters.InMemorySkillStore,
        "InMemoryToolRegistry": adapters.InMemoryToolRegistry,
    }


class _Chain:
    """A host's chain of three rungs, walked one way."""

    def __init__(self, parts: dict[str, Any]) -> None:
        self.rungs = ["rung-0", "rung-1", "rung-2"]
        self.at = 0
        self._parts = parts
        self.advances = 0

    def current_model_name(self) -> str:
        return self.rungs[self.at]

    def current(self) -> Any:
        return self._parts["InMemoryLLMProvider"]()

    async def advance(self, *, reason: str) -> bool:
        if self.at + 1 >= len(self.rungs):
            return False
        self.at += 1
        self.advances += 1
        return True


def _engine(*, preconditions: int = 0, chain: _Chain | None = None) -> Any:
    p = _parts()
    provider = p["InMemoryLLMProvider"]()
    for _ in range(6):
        provider.queue_response(text="hi", input_tokens=5, output_tokens=3)
    config = p["QueryEngineConfig"](
        run_id="r", tenant_id="t", session_id="s", model_name="rung-0",
        rc=p["LoopConstants"](model_context_window=65536),
        tool_preconditions=tuple(p["ToolPrecondition"](tool=f"T{i}") for i in range(preconditions)),
    )
    kwargs: dict[str, Any] = {}
    if chain is not None:
        kwargs["provider_chain"] = chain
    return p["QueryEngine"](
        config=config,
        llm_provider=provider,
        tool_registry=p["InMemoryToolRegistry"](),
        event_stream=p["InMemoryEventStream"](),
        hook_manager=p["InMemoryHookManager"](),
        skill_store=p["InMemorySkillStore"](),
        blob_store=p["InMemoryBlobStore"](),
        **kwargs,
    )


def _user(text: str) -> Any:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


def _assistant(text: str) -> Any:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole.assistant, content_blocks=[TextBlock(text=text)])


def _shown(value: Any) -> Any:
    if isinstance(value, int) and not isinstance(value, bool):
        return str(value)
    return repr(value)[:120]


def _fail(exc: BaseException) -> str:
    return f"{type(exc).__name__}: {exc}"[:160]


async def _drive(engine: Any, message: Any) -> dict[str, Any]:
    """One turn: what it yielded, or the exception it raised, and what stayed."""
    out: dict[str, Any] = {}
    seen: list[str] = []
    if str(getattr(engine.state, "value", engine.state)) == "completed":
        engine.rearm()
    try:
        async for event in engine.run(message):
            seen.append(str(getattr(event.type, "value", event.type)))
            if seen[-1] == "error":
                out["error_message"] = str(getattr(event, "payload", {}).get("message", ""))[:160]
        out["turn"] = seen
    except BaseException as exc:  # noqa: BLE001 - the class and the text are the answer
        out["turn"] = _fail(exc)
        out["before_the_error"] = seen
    out["turn_count"] = engine.turn_count
    out["history"] = len(engine.history)
    out["state"] = str(getattr(engine.state, "value", engine.state))
    return out


def _requests(engine: Any) -> list[list[str]]:
    """The messages of every request the provider got, as role and text."""
    rows = []
    for call in getattr(engine.llm, "calls", ()):
        rows.append(
            [
                f"{m.role.value}:{''.join(getattr(b, 'text', '') for b in m.content_blocks)}"
                for m in call.messages
            ]
        )
    return rows


async def _built(*, preconditions: int = 0, chain: _Chain | None = None, turns: int = 2) -> dict[str, Any]:
    """A snapshot of an engine after ``turns`` completed turns."""
    engine = _engine(preconditions=preconditions, chain=chain)
    for i in range(turns):
        if i:
            engine.rearm()
        async for _ in engine.run(_user(f"q{i}")):
            pass
    return engine.snapshot()


def _walk(base: dict[str, Any], path: list[Any], value: Any) -> dict[str, Any]:
    snapshot = copy.deepcopy(base)
    node = snapshot
    for key in path[:-1]:
        node = node[key]
    node[path[-1]] = value
    return snapshot


def _read(snapshot: dict[str, Any], path: list[Any]) -> Any:
    for key in path:
        snapshot = snapshot[key]
    return snapshot


async def _resumed(
    engine: Any, snapshot: dict[str, Any], row: dict[str, Any], path: list[Any]
) -> bool:
    try:
        await engine.resume_from_snapshot(snapshot)
    except BaseException as exc:  # noqa: BLE001
        row["resume"] = _fail(exc)
        return False
    row["resume"] = "ok"
    try:
        row["after_resume"] = _shown(_read(engine.snapshot(), path))
    except BaseException as exc:  # noqa: BLE001
        row["after_resume"] = _fail(exc)
    return True


async def precondition_index() -> list[dict[str, Any]]:
    from protocore.contracts.types import Message, MessageRole, ToolResultBlock, ToolUseBlock

    rows = []
    path = ["tool_precondition_index"]
    for entries in (0, 1, 2):
        # A run between turns: its history is a finished exchange, its state
        # pending (a rearm would reset the very counter under test).
        resting = _engine(preconditions=entries)
        resting.history.extend([_user("q0"), _assistant("hi")])
        base = resting.snapshot()
        # A history that ends on a tool call still waiting for its result.
        waiting = _engine(preconditions=entries)
        waiting.history.append(
            Message(
                role=MessageRole.assistant,
                content_blocks=[ToolUseBlock(tool_call_id="c1", name="T0", arguments_json="{}")],
            )
        )
        waiting_base = waiting.snapshot()
        for label, relative in RELATIVE.items():
            value = relative(entries)
            for scenario in ("turn", "tool_result", "calls"):
                row: dict[str, Any] = {
                    "field": "tool_precondition_index", "len": entries, "value": label,
                    "scenario": scenario,
                }
                engine = _engine(preconditions=entries)
                snapshot = _walk(waiting_base if scenario == "tool_result" else base, path, value)
                if not await _resumed(engine, snapshot, row, path):
                    rows.append(row)
                    continue
                if scenario == "turn":
                    row.update(await _drive(engine, _user("go")))
                elif scenario == "tool_result":
                    result = Message(
                        role=MessageRole.tool,
                        content_blocks=[
                            ToolResultBlock(tool_call_id="c1", content="ok", is_error=False)
                        ],
                    )
                    row.update(await _drive(engine, result))
                else:
                    row.update(_calls(engine))
                try:
                    row["after"] = _shown(_read(engine.snapshot(), path))
                    row["calls"] = _shown(_read(engine.snapshot(), ["tool_precondition_calls"]))
                    row["attempts"] = _shown(_read(engine.snapshot(), ["tool_precondition_attempts"]))
                except BaseException as exc:  # noqa: BLE001
                    row["after"] = _fail(exc)
                rows.append(row)
    return rows


def _calls(engine: Any) -> dict[str, Any]:
    """The module's own functions, each on the engine as it stands."""
    from protocore.contracts.types import ToolCall
    from protocore.runtime import run_tool_preconditions as module

    call = ToolCall(id="c1", name="T0", arguments={})
    steps = {
        "current_entry": lambda: module.current_entry(engine),
        "outstanding_tool": lambda: module.outstanding_tool(engine),
        "is_exhausted": lambda: module.is_exhausted(engine),
        "failure_message": lambda: module.failure_message(engine),
        "charge_attempt": lambda: module.charge_attempt(engine, error="boom"),
        "observe_tool_result": lambda: module.observe_tool_result(
            engine, call, "ok", is_error=False
        ),
    }
    out: dict[str, Any] = {}
    for name, step in steps.items():
        try:
            result = step()
            out[name] = "None" if result is None else repr(result)[:100]
        except BaseException as exc:  # noqa: BLE001
            out[name] = _fail(exc)
    return out


async def retained_from_index() -> list[dict[str, Any]]:
    rows = []
    path = ["compact_checkpoint", "retained_from_index"]
    base = await _built()
    base["compact_checkpoint"] = {
        "entry_id": "ckpt",
        "summary": "folded",
        "retained_from_index": 0,
        "file_op_facts": [],
        "instructions": "",
        "reason": "manual",
    }
    length = len(base["history"])
    for label, relative in RELATIVE.items():
        value = relative(length)
        row: dict[str, Any] = {
            "field": "compact_checkpoint.retained_from_index", "len": length, "value": label,
        }
        engine = _engine()
        if await _resumed(engine, _walk(base, path, value), row, path):
            row.update(await _drive(engine, _user("go")))
            row["requests"] = _requests(engine)[-1:]
            try:
                row["after"] = _shown(_read(engine.snapshot(), path))
            except BaseException as exc:  # noqa: BLE001
                row["after"] = _fail(exc)
        rows.append(row)
    # The checkpoint the module reads from a row, and the view it makes.
    from protocore.runtime.compact_checkpoint import CompactCheckpoint, apply_checkpoint

    history = list(_engine().history) or [_user(f"m{i}") for i in range(length)]
    for label, relative in RELATIVE.items():
        value = relative(len(history))
        row = {"field": "CompactCheckpoint.from_dict", "len": len(history), "value": label}
        try:
            checkpoint = CompactCheckpoint.from_dict(
                {"entry_id": "e", "summary": "s", "retained_from_index": value}
            )
            row["index"] = _shown(checkpoint.retained_from_index)
            view = apply_checkpoint(history, checkpoint)
            row["view"] = [
                "".join(getattr(b, "text", "") for b in m.content_blocks) for m in view
            ]
        except BaseException as exc:  # noqa: BLE001
            row["view"] = _fail(exc)
        rows.append(row)
    return rows


async def prefix_length() -> list[dict[str, Any]]:
    rows = []
    path = ["prompt_anchor", "prefix_length"]
    base = await _built()
    if not isinstance(base.get("prompt_anchor"), dict):
        base["prompt_anchor"] = {
            "model": "rung-0", "prompt_tokens": 7, "prefix_length": len(base["history"]),
        }
    length = len(base["history"])
    for label, relative in RELATIVE.items():
        value = relative(length)
        row: dict[str, Any] = {"field": "prompt_anchor.prefix_length", "len": length, "value": label}
        engine = _engine()
        snapshot = _walk(base, path, value)
        if await _resumed(engine, snapshot, row, path):
            try:
                row["anchor"] = _shown(engine.snapshot().get("prompt_anchor"))
            except BaseException as exc:  # noqa: BLE001
                row["anchor"] = _fail(exc)
            row.update(await _drive(engine, _user("go")))
            try:
                row["anchor_after"] = _shown(engine.snapshot().get("prompt_anchor"))
            except BaseException as exc:  # noqa: BLE001
                row["anchor_after"] = _fail(exc)
        rows.append(row)
    return rows


async def chain_advances() -> list[dict[str, Any]]:
    rows = []
    parts = _parts()
    source_chain = _Chain(parts)
    source = _engine(chain=source_chain)
    async for _ in source.run(_user("q")):
        pass
    source_chain.at = 2
    source_chain.advances = 2
    base = source.snapshot()
    base["provider_chain_advances"] = 2
    base["provider_chain_model_name"] = "rung-2"
    base["model_name"] = "rung-2"
    path = ["provider_chain_advances"]
    for label, relative in RELATIVE.items():
        value = relative(3)
        for walked in (0, 1):
            row: dict[str, Any] = {
                "field": "provider_chain_advances", "len": 3, "value": label, "walked": walked,
            }
            chain = _Chain(parts)
            engine = _engine(chain=chain)
            engine._provider_chain_advances = walked
            chain.at = walked
            snapshot = _walk(base, path, value)
            if value == 0:
                snapshot["provider_chain_model_name"] = "rung-0"
            if await _resumed(engine, snapshot, row, path):
                row.update(await _drive(engine, _user("go")))
            row["chain_at"] = chain.at
            row["chain_advances"] = chain.advances
            row["engine_advances"] = _shown(engine._provider_chain_advances)
            rows.append(row)
    return rows


async def lane_cursor() -> list[dict[str, Any]]:
    rows = []
    path = ["lanes", 0, "cursor"]
    base = await _built()
    base["lanes"] = [
        {"lane_id": "main", "cursor": 0, "model": "", "toolset": [], "locked_by": None, "diverged": False}
    ]
    length = len(base["history"])
    for label, relative in RELATIVE.items():
        value = relative(length)
        row: dict[str, Any] = {"field": "lanes.cursor", "len": length, "value": label}
        engine = _engine()
        if await _resumed(engine, _walk(base, path, value), row, path):
            row.update(await _drive(engine, _user("go")))
            try:
                row["after"] = _shown(_read(engine.snapshot(), path))
            except BaseException as exc:  # noqa: BLE001
                row["after"] = _fail(exc)
        rows.append(row)
    return rows


async def _main() -> None:
    for section in (precondition_index, retained_from_index, prefix_length, chain_advances, lane_cursor):
        for row in await section():
            print(json.dumps(row, sort_keys=True), flush=True)


if __name__ == "__main__":
    if len(sys.argv) > 1:
        sys.path.insert(0, sys.argv[1])
    asyncio.run(_main())
