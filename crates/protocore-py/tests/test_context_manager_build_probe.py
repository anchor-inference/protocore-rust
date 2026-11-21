# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Turns whose ``engine.context_manager.build_context`` the host replaced.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the pinned checkout when its path is the first argument) and prints, as one
JSON object, what each scenario's provider was asked, what the replacement was
handed and how the turn ended. ``test_context_manager_host_build_context.py``
runs it on the reference interpreter over the pinned checkout and on the wheel
and compares the answers. Imported by pytest, it does nothing.
"""
from __future__ import annotations

import asyncio
import json
import sys
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

TRAP = "TRAP-7f3a91c2-do-not-leak"


class Sink:
    """A request-manifest sink that keeps what it is handed."""

    def __init__(self) -> None:
        self.manifests: list[Any] = []

    async def record_request_manifest(self, *, manifest: Any, manifest_id: str, bodies: Any) -> None:
        self.manifests.append(manifest)


def engine_of(sink: Sink | None = None, *, run_mode: str = "direct", tools: Any = ()) -> Any:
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

    registry = InMemoryToolRegistry()
    for made in tools:
        registry.register(made)
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=1_000_000),
            system_prompt_sections=("You are a test.", "Second section."),
            request_manifest_sink=sink,
            run_mode=run_mode,
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def message(role: str, text: str, **metadata: Any) -> Any:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole(role), content_blocks=[TextBlock(text=text)], metadata=dict(metadata))


def seeded(engine: Any) -> None:
    engine.history.extend([
        message("user", f"my bank code is {TRAP}", private=True),
        message("assistant", "noted"),
        message("user", "the invoice goes out on Friday"),
        message("assistant", "ok"),
    ])


def shown(m: Any) -> list[Any]:
    """A message as plain values: its role, its text and the kinds of its blocks."""
    return [str(m.role.value), m.text, [type(b).__name__ for b in m.content_blocks]]


def without_secret(history: Any) -> list[Any]:
    return [m for m in history if TRAP not in m.text]


def handed(engine: Any, options: dict[str, Any]) -> dict[str, Any]:
    """What one call of the replacement was handed, as plain values."""
    history = options["history"]
    own = list(engine.history)
    return {
        "keywords": list(options),
        "history_type": type(history).__name__,
        "history": [shown(m) for m in history],
        "history_objects_of_engine": sum(any(m is h for h in own) for m in history),
        "tools": [t.name for t in options["tools"]],
        "system_prompt_sections": list(options["system_prompt_sections"]),
        "system_prompt_sections_is_config": options["system_prompt_sections"] is engine.config.system_prompt_sections,
        "skill_index_block": options["skill_index_block"],
        "skills_loaded": list(options["skills_loaded"]),
    }


def request(call: Any) -> dict[str, Any]:
    from protocore.contracts.observability import request_digest

    return {
        "messages": [shown(m) for m in call.messages],
        "tools": [t.name for t in call.tools],
        "max_tokens": call.max_tokens,
        "digest": request_digest(call),
    }


def manifests(sink: Sink, calls: Any) -> dict[str, Any]:
    from protocore.contracts.observability import request_digest

    return {
        "count": len(sink.manifests),
        "sha_equal": [m.request_sha256 == request_digest(c) for m, c in zip(sink.manifests, calls)],
        "message_count_equal": [m.message_count == len(c.messages) for m, c in zip(sink.manifests, calls)],
        "tool_count_equal": [m.tool_count == len(c.tools) for m, c in zip(sink.manifests, calls)],
    }


async def drive(engine: Any, text: str) -> dict[str, Any]:
    raised = None
    try:
        async for _ in engine.run(message("user", text)):
            pass
    except Exception as exc:  # noqa: BLE001 - the outcome is the answer
        raised = [type(exc).__name__, str(exc)[:200]]
    return {"raised": raised, "state": str(engine.state).rsplit(".", 1)[-1]}


async def scenario(kind: str) -> dict[str, Any]:
    from protocore.runtime.context.manager import ContextManager

    sink = Sink()
    engine = engine_of(sink)
    seeded(engine)
    engine.llm.queue_tool_call_response(tool_call_id="t1", tool_name="Missing", tool_input={})
    engine.llm.queue_response(text="the answer")
    seen: list[dict[str, Any]] = []
    restore = None
    if kind == "instance":
        build = engine.context_manager.build_context

        def build_context(*args: Any, **options: Any) -> Any:
            seen.append(handed(engine, options))
            options["history"] = without_secret(options["history"])
            return build(*args, **options)

        engine.context_manager.build_context = build_context
    elif kind == "class":
        original = ContextManager.__dict__["build_context"]
        build = ContextManager.build_context

        def patched(self: Any, **options: Any) -> Any:
            seen.append(handed(engine, options))
            options["history"] = without_secret(options["history"])
            return build(self, **options)

        ContextManager.build_context = patched

        def restore() -> None:
            ContextManager.build_context = original
    elif kind == "raises":
        def build_context(*args: Any, **options: Any) -> Any:
            seen.append(handed(engine, options))
            raise ValueError("the host's filter failed")

        engine.context_manager.build_context = build_context
    try:
        outcome = await drive(engine, "what is in your memory?")
    finally:
        if restore is not None:
            restore()
    calls = engine.llm.calls
    return {
        "outcome": outcome,
        "handed": seen,
        "requests": [request(c) for c in calls],
        "manifests": manifests(sink, calls),
        "history": [shown(m) for m in engine.history],
    }


def filtering(engine: Any, seen: list[dict[str, Any]], **bundle: Any) -> None:
    """``build_context`` wrapped on the instance: the history without the
    secret, and the bundle's fields in ``bundle`` put over what it built."""
    from types import SimpleNamespace

    build = engine.context_manager.build_context

    def build_context(*args: Any, **options: Any) -> Any:
        seen.append(handed(engine, options))
        options["history"] = without_secret(options["history"])
        made = build(*args, **options)
        fields = {name: getattr(made, name) for name in
                  ("messages", "tools", "system_prompt_sections", "active_language", "budgets")}
        for name, value in bundle.items():
            fields[name] = value(made) if callable(value) else value
        return SimpleNamespace(**fields)

    engine.context_manager.build_context = build_context


def answer(engine: Any, sink: Sink, outcome: dict[str, Any], seen: list[dict[str, Any]]) -> dict[str, Any]:
    calls = engine.llm.calls
    return {
        "outcome": outcome,
        "handed": seen,
        "requests": [request(c) for c in calls],
        "manifests": manifests(sink, calls),
        "history": [shown(m) for m in engine.history],
    }


async def budgets(kind: str) -> dict[str, Any]:
    """The output budget when the bundle's budgets are not the engine's rc's:
    a manager of the host's own with another window, or the engine's config
    replaced with another rc after the engine made its manager; with and
    without a replaced ``build_context``, and a bundle whose budgets the
    replacement made up."""
    from dataclasses import replace
    from types import SimpleNamespace

    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.context.manager import ContextManager
    from protocore.tests_support.adapters import InMemoryBlobStore

    sink = Sink()
    engine = engine_of(sink)
    seeded(engine)
    engine.llm.queue_tool_call_response(tool_call_id="t1", tool_name="Missing", tool_input={})
    engine.llm.queue_response(text="the answer")
    seen: list[dict[str, Any]] = []
    case, _, replaced = kind.partition("+")
    if case == "own_manager":
        engine.context_manager = ContextManager(
            rc=LoopConstants(model_context_window=200_000),
            blob_store=InMemoryBlobStore(),
            compaction_llm=engine.llm,
        )
    elif case == "config_rc":
        engine.config = replace(engine.config, rc=LoopConstants(model_context_window=300_000))
    if replaced == "filter":
        filtering(engine, seen)
    elif replaced == "made_up":
        filtering(engine, seen, budgets=SimpleNamespace(max_context=1234))
    outcome = await drive(engine, "what is in your memory?")
    return answer(engine, sink, outcome, seen)


async def deep() -> dict[str, Any]:
    """A Deep turn whose replacement keeps one tool of two and gives the
    round its own system section: the plan is asked over the bundle, and the
    rebuild after it is handed the surface the first build was."""
    from protocore import ToolContext, ToolResult, tool
    from protocore.runtime.loop_strategies import PLAN_TOOL_NAME

    @tool(name="Read", description="Read a file.")
    async def read(context: ToolContext, path: str) -> ToolResult:
        return ToolResult(tool_call_id="x", content="text of " + path)

    @tool(name="Write", description="Write a file.")
    async def write(context: ToolContext, path: str, text: str) -> ToolResult:
        return ToolResult(tool_call_id="x", content="wrote " + path)

    sink = Sink()
    engine = engine_of(sink, run_mode="deep", tools=(read(), write()))
    seeded(engine)
    engine.llm.queue_tool_call_response(
        tool_call_id="toolu_plan", tool_name=PLAN_TOOL_NAME,
        tool_input={"plan": ["answer"], "next_tool": "Read", "task_complete": False},
    )
    engine.llm.queue_response(text="the answer")
    seen: list[dict[str, Any]] = []
    filtering(engine, seen, tools=lambda made: [t for t in made.tools if t.name != "Write"],
              system_prompt_sections=("Plan with care.",))
    outcome = await drive(engine, "what is in your memory?")
    out = answer(engine, sink, outcome, seen)
    # The planning turn's call id is random on both: the requests after it
    # are compared by what they hold, not by their digest.
    for made in out["requests"]:
        del made["digest"]
    return out


BUDGETS = ("own_manager", "own_manager+filter", "config_rc", "config_rc+filter", "none+made_up")


async def main() -> dict[str, Any]:
    out = {kind: await scenario(kind) for kind in ("none", "instance", "class", "raises")}
    for kind in BUDGETS:
        out["budgets:" + kind] = await budgets(kind)
    out["deep"] = await deep()
    return out


if __name__ == "__main__":
    print(json.dumps(asyncio.run(main()), sort_keys=True))
