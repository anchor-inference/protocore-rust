# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Every number of a snapshot's counters at the edges of ``int64`` and past them.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object per line: the field, the value, what
the resume did, and what the next steps that count on the field did (a
ledger entry, a turn, a snapshot). Collected by pytest it asks nothing;
``test_resume_counter_range.py`` runs it on both and compares.
"""
from __future__ import annotations

import asyncio
import copy
import json
import sys
from typing import Any

VALUES: dict[str, int] = {
    "-1": -1,
    "0": 0,
    "2**53-1": 2**53 - 1,
    "-(2**53-1)": -(2**53 - 1),
    "2**53": 2**53,
    "2**63-1": 2**63 - 1,
    "2**63": 2**63,
    "2**64": 2**64,
    "-2**63-1": -(2**63) - 1,
    "10**30": 10**30,
    "10**400": 10**400,
}


def _engine() -> Any:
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

    provider = InMemoryLLMProvider()
    for _ in range(3):
        provider.queue_response(text="hi", input_tokens=5, output_tokens=3)
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=65536),
        ),
        llm_provider=provider,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _base() -> dict[str, Any]:
    engine = _engine()
    engine.record_tool_call("read", ok=True)
    snapshot = engine.snapshot()
    snapshot["longfile_mutation_deltas"] = [1]
    snapshot["compaction"]["failed_anchor_keys"] = {"k": 1}
    return snapshot


def _paths(value: Any, path: list[Any]):
    if isinstance(value, bool):
        return
    if isinstance(value, int):
        yield path
    elif isinstance(value, dict):
        for key, item in value.items():
            yield from _paths(item, [*path, key])
    elif isinstance(value, list):
        for index, item in enumerate(value[:1]):
            yield from _paths(item, [*path, index])


def _get(snapshot: Any, path: list[Any]) -> Any:
    for key in path:
        snapshot = snapshot[key]
    return snapshot


def _put(snapshot: Any, path: list[Any], value: Any) -> None:
    for key in path[:-1]:
        snapshot = snapshot[key]
    snapshot[path[-1]] = value


def _shown(value: Any) -> Any:
    if isinstance(value, int) and not isinstance(value, bool):
        return str(value) if abs(value) < 2**200 else f"int of {value.bit_length()} bits"
    return repr(value)[:80]


async def _case(base: dict[str, Any], path: list[Any], label: str, value: int) -> dict[str, Any]:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    out: dict[str, Any] = {"field": ".".join(map(str, path)), "value": label}
    snapshot = copy.deepcopy(base)
    _put(snapshot, path, value)
    engine = _engine()
    try:
        await engine.resume_from_snapshot(snapshot)
        out["resume"] = "ok"
    except BaseException as exc:  # noqa: BLE001 - the class is the answer
        out["resume"] = type(exc).__name__
        return out
    steps = (
        ("after_resume", lambda: _shown(_get(engine.snapshot(), path))),
        ("record", lambda: engine.record_tool_call("x", ok=True) or "ok"),
    )
    for name, step in steps:
        try:
            out[name] = step()
        except BaseException as exc:  # noqa: BLE001
            out[name] = type(exc).__name__
    try:
        events = [e async for e in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")]))]
        errors = [e for e in events if getattr(e.type, "value", e.type) == "error"]
        out["turn"] = "ok" if not errors else "error event"
    except BaseException as exc:  # noqa: BLE001
        out["turn"] = type(exc).__name__
    try:
        out["after_turn"] = _shown(_get(engine.snapshot(), path))
    except BaseException as exc:  # noqa: BLE001
        out["after_turn"] = type(exc).__name__
    return out


async def _main() -> None:
    base = _base()
    for path in _paths(base, []):
        if path == ["schema_version"]:
            continue
        for label, value in VALUES.items():
            print(json.dumps(await _case(base, path, label, value)), flush=True)


if __name__ == "__main__":
    if len(sys.argv) > 1:
        sys.path.insert(0, sys.argv[1])
    asyncio.run(_main())
