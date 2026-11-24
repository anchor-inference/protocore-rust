# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The raw turn streams asked of the pin and of the wheel.

``_query_raw(engine)`` and ``_stream_one_assistant_message(engine, context)``
yield the turn's events before the engine's public delivery boundary: no
outcome stamped on the terminal ``message_stop``, no reader envelope held in
gated delivery. Run as a script this module imports ``protocore`` from
wherever ``sys.path`` finds it (the installed wheel, or the pinned checkout
when its path is the first argument), drives every case of ``CASES`` and
prints one JSON object: case name -> answer. Collected by pytest it asks
nothing; ``test_query_b_raw_parity.py`` runs it twice and compares.

A case answers with the events in the order they came (type and payload),
what ended the stream (its end, or the exception it raised), and what the
engine reads afterwards (state, history).
"""
from __future__ import annotations

import asyncio
import enum
import json
import os
import sys
import warnings
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


#: Keys whose values are the clock's, not the turn's.
VOLATILE = frozenset({"created_at", "timestamp", "ts", "elapsed_ms", "duration_ms", "started_at", "ended_at"})


def plain(value: Any) -> Any:
    """A value both worlds can compare as JSON."""
    if hasattr(value, "model_dump"):
        return plain(value.model_dump(mode="json"))
    if isinstance(value, enum.Enum):
        return plain(value.value)
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items() if k not in VOLATILE}
    if isinstance(value, (frozenset, set)):
        return ["<set>", *sorted(plain(v) for v in value)]
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    if isinstance(value, (str, int, float, bool)) or value is None:
        return value
    return repr(value)


def event(evt) -> list:
    """An event as its type and payload, in the order it came."""
    return [plain(evt.type), plain(evt.payload)]


def q():
    from protocore.runtime import query

    return query


def message(role: str, body: str):
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole(role), content_blocks=[TextBlock(text=body)])


def failing_provider(error: str, **kwargs: Any):
    """A provider whose stream raises ``error`` of ``protocore.contracts.llm``
    (or a builtin exception of that name) after its first event."""
    import builtins

    from protocore.contracts import llm as errors
    from protocore.tests_support.adapters import InMemoryLLMProvider

    class Failing(InMemoryLLMProvider):
        async def stream_with_tools(self, request):  # noqa: ANN001 - the port's signature
            from protocore.contracts.llm import LLMStreamEvent

            yield LLMStreamEvent(name="message_start", payload={})
            raise (getattr(errors, error, None) or getattr(builtins, error))("provider exploded", **kwargs)

    return Failing()


def hanging_provider():
    """A provider whose stream opens a text block, sends one delta and then
    waits for ever."""
    from protocore.tests_support.adapters import InMemoryLLMProvider

    class Hanging(InMemoryLLMProvider):
        async def stream_with_tools(self, request):  # noqa: ANN001 - the port's signature
            from protocore.contracts.llm import LLMStreamEvent

            yield LLMStreamEvent(name="message_start", payload={})
            yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
            yield LLMStreamEvent(name="content_block_delta", payload={"text": "hel", "kind": "text"})
            await asyncio.Event().wait()

    return Hanging()


def engine(*, provider=None, tools=(), lifecycle_hooks=None, **config: Any):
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
    for tool in tools:
        registry.register(tool)
    e = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=8192, typed_hooks_enabled=lifecycle_hooks is not None),
            **config,
        ),
        llm_provider=provider if provider is not None else InMemoryLLMProvider(),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        **({} if lifecycle_hooks is None else {"lifecycle_hooks": lifecycle_hooks}),
    )
    e.history.append(message("user", "hi"))
    return e


def agent_tool():
    """A delegation tool (declared in the delegating role): each call is a
    branch of a subagent fan-out and runs a child engine of its own through
    ``run()``, whose events come out of the child's public delivery boundary
    whatever the parent's stream is; the result names them, and whether the
    child's terminal ``message_stop`` carries the run's outcome."""
    from protocore.contracts.tools import Tool
    from protocore.contracts.types import ToolDefinition, ToolParameterSchema, ToolResult

    class Agent(Tool):
        @property
        def name(self) -> str:
            return "Agent"

        @property
        def definition(self) -> ToolDefinition:
            return ToolDefinition(
                name="Agent",
                description="Hand a task to a subagent.",
                parameters=ToolParameterSchema(properties={"task": {"type": "string"}}),
            )

        async def invoke(self, context, arguments):  # noqa: ANN001 - the port's signature
            child = engine()
            child.history.clear()
            child.llm.queue_response(text=f"child {arguments.get('task', '')}")
            seen = []
            async for evt in child.run(message("user", "sub")):
                kind = plain(evt.type)
                seen.append([kind, "outcome" in evt.payload] if kind == "message_stop" else kind)
            return ToolResult(tool_call_id="", content=json.dumps(seen), is_error=False)

    return Agent()


def delegation_engine(**config):
    """Two delegation calls in one assistant message (a parallel subagent
    batch), then the answer."""
    from protocore.contracts.tool_roles import ToolRole, ToolRoleMap

    e = engine(tools=[agent_tool()], tool_roles=ToolRoleMap.declare({"Agent": [ToolRole.delegates_work]}),
               **config)
    e.llm.queue_multi_tool_call_response(
        tool_calls=[("a1", "Agent", {"task": "one"}), ("a2", "Agent", {"task": "two"})]
    )
    e.llm.queue_response(text="both done")
    return e


def echo_tool(*, hang: bool = False):
    from protocore.contracts.tools import Tool
    from protocore.contracts.types import ToolDefinition, ToolParameterSchema, ToolResult

    class Echo(Tool):
        @property
        def name(self) -> str:
            return "echo"

        @property
        def definition(self) -> ToolDefinition:
            return ToolDefinition(
                name="echo",
                description="Echo the text.",
                parameters=ToolParameterSchema(properties={"text": {"type": "string"}}),
            )

        async def invoke(self, context, arguments):  # noqa: ANN001 - the port's signature
            if hang:
                await asyncio.Event().wait()
            return ToolResult(tool_call_id="", content=str(arguments.get("text", "")), is_error=False)

    return Echo()


def after(e) -> dict:
    """What the engine reads once the stream ended."""
    return {
        "state": plain(e.state),
        "history": [[plain(m.role), [plain(b) for b in m.content_blocks]] for m in e.history],
    }


async def drive(stream, *, stop_after=None, close_after=None, cancel_after=None, throw_after=None,
                engine_=None) -> dict:
    """Iterate ``stream`` in a task of its own; ``engine.stop()`` once the
    event of type ``stop_after`` came, ``aclose()`` the stream once
    ``close_after`` came, ``athrow()`` a ``ValueError`` into it once
    ``throw_after`` came (what ``athrow`` gave back, then the rest of the
    stream), or cancel the iterating task from outside once ``cancel_after``
    came and the stream is parked in the provider or the tool (both hang
    there). A task that ends cancelled says so; an end by the thrown error
    says whether it is that very object."""
    seen: list = []
    ended: list = ["end"]
    reached = asyncio.Event()

    thrown = ValueError("injected into yield")

    async def iterate() -> None:
        nonlocal stop_after, cancel_after, throw_after, ended
        try:
            async for evt in stream:
                seen.append(event(evt))
                kind = plain(evt.type)
                if throw_after is not None and kind == throw_after:
                    throw_after = None
                    try:
                        seen.append(["athrow gave", event(await stream.athrow(thrown))])
                    except StopAsyncIteration:
                        seen.append(["athrow ended the stream"])
                        break
                if stop_after is not None and kind == stop_after:
                    stop_after = None
                    engine_.stop()
                if cancel_after is not None and kind == cancel_after:
                    cancel_after = None
                    reached.set()
                if close_after is not None and kind == close_after:
                    await stream.aclose()
                    ended = ["closed"]
                    break
        except BaseException as error:  # noqa: BLE001 - the answer is the error
            ended = ["raised", type(error).__name__, str(error)]
            if error is thrown:
                ended.append("the thrown object")
            if isinstance(error, asyncio.CancelledError):
                raise

    task = asyncio.ensure_future(iterate())
    if cancel_after is not None:
        waiter = asyncio.ensure_future(reached.wait())
        await _within(asyncio.wait([task, waiter], return_when=asyncio.FIRST_COMPLETED),
                      f"the stream before {cancel_after!r}")
        waiter.cancel()
        if not task.done():
            await asyncio.sleep(0.05)
            task.cancel()
    await _within(asyncio.wait([task]), "the stream")
    if task.cancelled():
        ended = [*ended, "task cancelled"]
    return {"events": seen, "ended": ended}


#: How long one stream of a case may take to end, in seconds. A case parks
#: its provider or tool on purpose; a stream still running past this is a
#: hang, and the probe stops at once with an exit status the parity test
#: reports, rather than wait for ever.
DEADLINE_S = 60.0


async def _within(awaitable, what: str):
    try:
        return await asyncio.wait_for(asyncio.shield(awaitable), DEADLINE_S)
    except asyncio.TimeoutError:
        sys.stderr.write(f"probe hang: {what} did not end within {DEADLINE_S:.0f} s\n")
        sys.stderr.flush()
        os._exit(97)


def run(make) -> dict:
    async def go():
        return await make()

    return asyncio.run(go())


#: The payloads of the ``run_finalize`` coordinates the registry of the
#: case being asked saw (``finalize_audit``), by the registry's ``id``.
FINALIZED: dict[int, list] = {}

#: Every registry ``finalize_audit`` made, kept for the life of the process:
#: the ``id`` of a registry the interpreter freed goes to the next object
#: made, and that object (another case's registry, or an engine's own) would
#: read the earlier case's payloads under it. Which object gets the address
#: is the allocator's, so a probe that frees them answers differently from
#: one run to the next, and between interpreter versions.
AUDITED: list = []


def finalize_audit():
    """A lifecycle registry that keeps the payload of every ``run_finalize``."""
    from protocore.contracts.middleware import RegistrationKind
    from protocore.contracts.types import HookEvent
    from protocore.hooks import HookManager

    registry = HookManager()
    AUDITED.append(registry)
    seen = FINALIZED[id(registry)] = []
    registry.register(HookEvent.run_finalize, RegistrationKind.observe,
                      lambda ctx: seen.append(dict(ctx.payload)), owner="audit")
    return registry


def raw(e, **how):
    async def go():
        out = await drive(q()._query_raw(e), engine_=e, **how)
        out["engine"] = after(e)
        if id(e.lifecycle_hooks) in FINALIZED:
            out["run_finalize"] = plain(FINALIZED[id(e.lifecycle_hooks)])
        return out

    return run(go)


def context_of(e):
    return e.context_manager.build_context(
        history=list(e.history),
        tools=[],
        system_prompt_sections=e.config.system_prompt_sections,
    )


def messages(e, **how):
    from protocore.runtime.loop_state import LoopState

    async def go():
        e.transition_to(LoopState.RUNNING)
        e.begin_wire_round()
        out = await drive(q()._stream_one_assistant_message(e, context_of(e)), engine_=e, **how)
        out["engine"] = after(e)
        return out

    return run(go)


CASES: dict[str, Any] = {}


def text_engine(**config):
    e = engine(**config)
    e.llm.queue_response(text="hello there", output_tokens=3)
    return e


def tool_engine(*, hang: bool = False, **config):
    e = engine(tools=[echo_tool(hang=hang)], **config)
    e.llm.queue_tool_call_response(tool_call_id="c1", tool_name="echo", tool_input={"text": "ping"})
    e.llm.queue_response(text="done")
    return e


CASES["_query_raw.text"] = lambda: raw(text_engine())
CASES["_query_raw.tool_round"] = lambda: raw(tool_engine())
CASES["_query_raw.gated"] = lambda: raw(text_engine(verification_delivery="gated"))
CASES["_query_raw.stop_before_start"] = lambda: raw(_stopped(text_engine()))
CASES["_query_raw.stop_mid_stream"] = lambda: raw(text_engine(), stop_after="content_block_delta")
CASES["_query_raw.stop_mid_tool_round"] = lambda: raw(tool_engine(), stop_after="tool_use_stop")
CASES["_query_raw.aclose_mid_stream"] = lambda: raw(text_engine(), close_after="content_block_delta")
CASES["_query_raw.cancel_mid_stream"] = lambda: raw(
    engine(provider=hanging_provider()), cancel_after="content_block_delta"
)
CASES["_query_raw.cancel_mid_tool_round"] = lambda: raw(tool_engine(hang=True), cancel_after="tool_use_stop")
CASES["_query_raw.athrow_mid_stream"] = lambda: raw(
    text_engine(lifecycle_hooks=finalize_audit()), throw_after="content_block_delta"
)
CASES["_query_raw.athrow_at_message_start"] = lambda: raw(
    text_engine(lifecycle_hooks=finalize_audit()), throw_after="message_start"
)
CASES["_query_raw.athrow_mid_tool_round"] = lambda: raw(
    tool_engine(lifecycle_hooks=finalize_audit()), throw_after="tool_use_stop"
)
CASES["_query_raw.subagent_batch"] = lambda: raw(delegation_engine())
CASES["_query_raw.provider_error"] = lambda: raw(engine(provider=failing_provider("LLMProviderError", retryable=False)))
CASES["_query_raw.context_window"] = lambda: raw(engine(provider=failing_provider("LLMContextWindowExceeded")))
CASES["_query_raw.provider_crash"] = lambda: raw(engine(provider=failing_provider("RuntimeError")))
CASES["_stream_one_assistant_message.text"] = lambda: messages(text_engine())
CASES["_stream_one_assistant_message.tool_round"] = lambda: messages(tool_engine())
CASES["_stream_one_assistant_message.gated"] = lambda: messages(text_engine(verification_delivery="gated"))
CASES["_stream_one_assistant_message.stop_mid_stream"] = lambda: messages(
    text_engine(), stop_after="content_block_delta"
)
CASES["_stream_one_assistant_message.aclose_mid_stream"] = lambda: messages(
    text_engine(), close_after="content_block_delta"
)
CASES["_stream_one_assistant_message.cancel_mid_stream"] = lambda: messages(
    engine(provider=hanging_provider()), cancel_after="content_block_delta"
)
CASES["_stream_one_assistant_message.cancel_mid_tool_round"] = lambda: messages(
    tool_engine(hang=True), cancel_after="tool_use_stop"
)
CASES["_stream_one_assistant_message.athrow_mid_stream"] = lambda: messages(
    text_engine(), throw_after="content_block_delta"
)
CASES["_stream_one_assistant_message.athrow_at_message_start"] = lambda: messages(
    text_engine(), throw_after="message_start"
)
CASES["_stream_one_assistant_message.subagent_batch"] = lambda: messages(delegation_engine())
CASES["_stream_one_assistant_message.provider_error"] = lambda: messages(
    engine(provider=failing_provider("LLMProviderError", retryable=False))
)
CASES["_stream_one_assistant_message.provider_crash"] = lambda: messages(
    engine(provider=failing_provider("RuntimeError"))
)


def _stopped(e):
    e.stop()
    return e


def ask(case) -> list:
    try:
        return ["ok", plain(case())]
    except BaseException as error:  # noqa: BLE001 - the answer is the error
        return ["raised", type(error).__name__, str(error)]


def main() -> None:
    answers = {name: ask(case) for name, case in CASES.items()}
    json.dump(answers, sys.stdout, sort_keys=True)


if __name__ == "__main__":
    main()
