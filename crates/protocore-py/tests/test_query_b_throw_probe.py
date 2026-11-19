# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the turn's async generators do when the host throws into them or
closes them at each of their ``yield`` points, asked of the pin and of the
wheel.

Every generator of a turn the wheel builds natively (``QueryEngine.run``,
``_query_raw``, ``_projected_turn_events``, ``_stream_one_assistant_message``,
``_drive_one_stream``, ``_emit_llm_terminal``, ``_refuse_call_over_cap``,
``_salvage_truncated_write_to_disk``, ``resume``) is iterated once to count
its events; then, for every event ``k``, a fresh one is iterated to event
``k`` and the host does one of ``athrow(ValueError)``, ``athrow(GeneratorExit)``
or ``aclose()`` there. The answer is what that call gave or raised, the
events that came after it, how the stream ended, every lifecycle coordinate
the run fired with its payload, and what the engine reads afterwards (state,
history, usage rows).

The scenarios put a yield on every kind of event a turn hands on: a lifecycle
registry that observes every coordinate (``hook_fired`` at turn start,
context transform, request prepare, response received, request error and
run finalize), the usage ledger switched on (``usage_committed``), a tool
round, and a provider that fails once and is retried.

Run as a script this module imports ``protocore`` from wherever ``sys.path``
finds it (the installed wheel, or the pinned checkout when its path is the
first argument), asks every case of ``CASES`` and prints one JSON object:
case name -> answer. Collected by pytest it asks nothing;
``test_query_b_throw_parity.py`` runs it twice and compares.
"""
from __future__ import annotations

import asyncio
import gc
import json
import os
import sys
import warnings
from pathlib import Path
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])
if str(Path(__file__).resolve().parent) not in sys.path:
    sys.path.append(str(Path(__file__).resolve().parent))

import test_query_b_raw_probe as raw  # noqa: E402 - after the path of the build asked

def plain(value: Any) -> Any:
    """``raw.plain``, with the random operation ids of usage rows made one."""
    out = raw.plain(value)
    if isinstance(out, dict) and isinstance(out.get("operation_id"), str):
        out["operation_id"] = "op_<id>"
    if isinstance(out, dict):
        return {k: plain(v) if isinstance(v, (dict, list)) else v for k, v in out.items()}
    if isinstance(out, list):
        return [plain(v) if isinstance(v, (dict, list)) else v for v in out]
    return out


def event(evt) -> list:
    return [plain(evt.type), plain(evt.payload)]


message = raw.message


#: The lifecycle coordinates each case's registry saw, by the registry's id.
FIRED: dict[int, list] = {}


def observe_everything():
    """A lifecycle registry with an observer on every coordinate that takes
    one, keeping the coordinate's name and payload."""
    from protocore.contracts.middleware import RegistrationKind
    from protocore.contracts.types import HookEvent
    from protocore.hooks import HookManager

    registry = HookManager()
    # A fresh list: the id of a registry an earlier case freed may be reused.
    seen = FIRED[id(registry)] = []
    for point in HookEvent:
        try:
            registry.register(point, RegistrationKind.observe,
                              lambda ctx, point=point: seen.append([point.value, plain(dict(ctx.payload))]),
                              owner="audit")
        except Exception:  # noqa: BLE001 - a coordinate that takes no observer
            pass
    return registry


def engine(*, provider=None, tools=(), **config: Any):
    """An engine whose every coordinate is observed and whose usage ledger is
    on: each lifecycle coordinate and each usage commit is an event."""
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
            rc=LoopConstants(model_context_window=8192, typed_hooks_enabled=True, usage_ledger_enabled=True,
                              llm_transient_error_retry_backoff_base_seconds=0.0),
            **config,
        ),
        llm_provider=provider if provider is not None else InMemoryLLMProvider(),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        lifecycle_hooks=observe_everything(),
    )
    e.history.append(message("user", "hi"))
    return e


def text_engine():
    e = engine()
    e.llm.queue_response(text="hello there", output_tokens=3)
    return e


def tool_engine():
    e = engine(tools=[raw.echo_tool()])
    e.llm.queue_tool_call_response(tool_call_id="c1", tool_name="echo", tool_input={"text": "ping"})
    e.llm.queue_response(text="done")
    return e


def flaky_provider():
    """A provider whose first stream fails, retryably, after its first event;
    the next streams are the queued responses."""
    from protocore.contracts.llm import LLMProviderError, LLMStreamEvent
    from protocore.tests_support.adapters import InMemoryLLMProvider

    class Flaky(InMemoryLLMProvider):
        failed = False

        async def stream_with_tools(self, request):  # noqa: ANN001 - the port's signature
            if not Flaky.failed:
                Flaky.failed = True
                yield LLMStreamEvent(name="message_start", payload={})
                raise LLMProviderError("provider hiccup", retryable=True)
            async for item in super().stream_with_tools(request):
                yield item

    return Flaky()


def retry_engine():
    e = engine(provider=flaky_provider())
    e.llm.queue_response(text="second try", output_tokens=2)
    return e


def failing_engine():
    return engine(provider=raw.failing_provider("LLMProviderError", retryable=False))


def after(e) -> dict:
    out = raw.after(e)
    out["usage_rows"] = [plain(row.to_dict()) for row in getattr(e, "usage_rows", ())]
    return out


def context_of(e):
    return raw.context_of(e)


# ── The generators, each opened on a fresh engine ─────────────────────────

def open_run(make):
    def go():
        e = make()
        e.history.clear()
        return e, e.run(message("user", "hi"))

    return go


def open_query_raw(make):
    def go():
        e = make()
        from protocore.runtime import query

        return e, query._query_raw(e)

    return go


def open_projected(make):
    def go():
        e = make()
        from protocore.runtime import query

        return e, query._projected_turn_events(e)

    return go


def open_messages(make):
    def go():
        from protocore.runtime import query
        from protocore.runtime.loop_state import LoopState

        e = make()
        e.transition_to(LoopState.RUNNING)
        e.begin_wire_round()
        return e, query._stream_one_assistant_message(e, context_of(e))

    return go


def open_drive_one_stream(make):
    def go():
        from protocore.runtime import query
        from protocore.runtime.loop_state import LoopState

        e = make()
        e.transition_to(LoopState.RUNNING)
        e.begin_wire_round()
        return e, query._drive_one_stream(e, context_of(e), query._StreamAttemptResult())

    return go


def open_llm_terminal():
    from protocore.contracts.llm import LLMProviderError
    from protocore.runtime import query
    from protocore.runtime.loop_state import LoopState

    e = engine()
    e.transition_to(LoopState.RUNNING)
    return e, query._emit_llm_terminal(e, LLMProviderError("provider exploded"), kind="provider_error")


def call(name: str):
    from protocore.contracts.types import ToolCall

    return ToolCall(id="c9", name=name, arguments={"path": "a.txt", "content": "x"})


def open_over_cap():
    from protocore.runtime import query

    e = engine()
    return e, query._refuse_call_over_cap(e, call("read"))


def open_salvage():
    from protocore.runtime import query

    e = engine(tools=[raw.echo_tool()])
    return e, query._salvage_truncated_write_to_disk(e, call("echo"), "partial")


def open_resume(make):
    def go():
        from protocore.runtime import query

        e = make()
        snapshot = e.snapshot()
        e.history.clear()
        return e, query.resume(e, snapshot, message=message("user", "hi"))

    return go


#: What the host does at the event: the operation and the exception thrown.
OPS = ("athrow_value_error", "athrow_generator_exit", "aclose")


async def iterate(opened, op: str | None, at: int | None) -> dict:
    """Iterate a fresh generator; at event ``at`` do ``op``. The loop is let
    run a few times afterwards, so what the pin leaves to its asyncgen
    finalizer hook has run by the time the engine is read."""
    e, gen = opened()
    seen: list = []
    ended: list = ["end"]
    thrown: BaseException | None = None
    if op == "athrow_value_error":
        thrown = ValueError("thrown at a yield")
    elif op == "athrow_generator_exit":
        thrown = GeneratorExit()
    index = 0
    try:
        async for evt in gen:
            seen.append(event(evt))
            if index == at:
                try:
                    if op == "aclose":
                        await gen.aclose()
                        seen.append(["aclose returned"])
                        ended = ["closed"]
                        break
                    seen.append(["athrow gave", event(await gen.athrow(thrown))])
                except StopAsyncIteration:
                    seen.append(["athrow ended the stream"])
                    break
                except BaseException as error:  # noqa: BLE001 - the answer is the error
                    seen.append(["the call raised", type(error).__name__, str(error), error is thrown])
                    ended = ["after the call"]
                    break
            index += 1
    except BaseException as error:  # noqa: BLE001 - the answer is the error
        ended = ["raised", type(error).__name__, str(error), error is thrown]
        if isinstance(error, asyncio.CancelledError):
            raise
    del gen
    gc.collect()
    for _ in range(8):
        await asyncio.sleep(0)
    return {
        "events": seen,
        "ended": ended,
        "fired": FIRED.get(id(getattr(e, "lifecycle_hooks", None)), []),
        "engine": after(e),
    }


def ask(opened, op, at) -> list:
    async def go():
        return await asyncio.wait_for(iterate(opened, op, at), raw.DEADLINE_S)

    try:
        return ["ok", plain(asyncio.run(go()))]
    except BaseException as error:  # noqa: BLE001 - the answer is the error
        return ["raised", type(error).__name__, str(error)]


#: Generator -> opener; each opener makes a fresh engine and generator.
GENERATORS: dict[str, Any] = {}
for label, make in (("text", text_engine), ("tool_round", tool_engine), ("retry", retry_engine),
                    ("provider_error", failing_engine)):
    GENERATORS[f"QueryEngine.run.{label}"] = open_run(make)
    GENERATORS[f"_query_raw.{label}"] = open_query_raw(make)
    GENERATORS[f"_projected_turn_events.{label}"] = open_projected(make)
    GENERATORS[f"_stream_one_assistant_message.{label}"] = open_messages(make)
for label, make in (("text", text_engine), ("tool_round", tool_engine)):
    GENERATORS[f"_drive_one_stream.{label}"] = open_drive_one_stream(make)
    GENERATORS[f"resume.{label}"] = open_resume(make)
GENERATORS["_emit_llm_terminal"] = open_llm_terminal
GENERATORS["_refuse_call_over_cap"] = open_over_cap
GENERATORS["_salvage_truncated_write_to_disk"] = open_salvage


def main() -> None:
    only = os.environ.get("THROW_PROBE_ONLY")
    answers: dict[str, Any] = {}
    for name, opened in GENERATORS.items():
        if only and not name.startswith(only):
            continue
        whole = ask(opened, None, None)
        answers[f"{name}.whole"] = whole
        count = len(whole[1]["events"]) if whole[0] == "ok" else 0
        for at in range(count):
            for op in OPS:
                answers[f"{name}.{op}@{at}"] = ask(opened, op, at)
    json.dump(answers, sys.stdout, sort_keys=True)


if __name__ == "__main__":
    main()
