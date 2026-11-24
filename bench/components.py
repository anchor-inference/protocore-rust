# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The parts of a turn that are measurable one by one, on the reference and on the wheel.

Run with the interpreter of the implementation it measures (the reference:
the pinned checkout on ``PYTHONPATH``; the wheel: its venv):

    python bench/components.py --json out.json [--repeat 7] [--quick]

Components (the same inputs on both; every number is milliseconds per call,
median and p95 of ``--repeat`` runs after one warm-up):

* ``request build h=N``: ``build_llm_request`` over a history of N messages
  and ``estimate_request_prompt_tokens`` of what it built, N in 0 / 1k / 3k /
  8k - what a turn does before every provider call;
* ``estimate history h=N``: ``estimate_history_tokens_uncalibrated`` of the
  same history, warm (the estimator's cache filled by the warm-up), the part
  of the request budget the wheel has built;
* ``trim stale results h=N``: ``trim_stale_results`` (switched on) over a
  history whose every third message is a tool result longer than the stale
  limit, and how many results it cut (``note``);
* ``migrate snapshot vK``: ``migrate_snapshot`` of an engine snapshot with
  3 000 messages at version 11 (as written), 10 and 1 (the whole chain);
* ``model_dump h=3000`` / ``model_validate h=3000``: every message of a
  3 000-message history dumped as JSON, and validated back;
* ``render prompts``: every recorded case of the pin's prompt goldens that
  renders a bundled template (``export/gate/golden/prompts.jsonl``), and
  ``render leader_system`` the system prompt's cases alone;
* ``persist history h=1k`` / ``h=10k``: one round's hand-over of the history
  (``persist_history``) to a host's store that writes a JSON row per message
  it is handed and stamps each in its metadata - the host adds a message by
  assigning the history its objects plus the new one; ``note`` says how many
  rounds were handed over as rewrites (an append writes one row, a rewrite
  every row);
* ``assign stamped history h=10k``, ``text turn h=10k`` / ``... stamped``: a
  history whose every message the host changed in place
  (``metadata.setdefault``), assigned back with one new message, and a text
  turn over 10k short text messages without and with that change;
* ``turn text h=N live queues`` / ``turn one tool call h=N live queues``:
  ``turn_bench.py``'s turns of the same name without the suffix (the same
  engine, history and scripted answers), with plain lists assigned to
  ``engine._steer_queue`` and ``engine._follow_up_queue`` before the turn,
  as a host that keeps the queues itself does; N in 1k / 3k;
* ``text turn host build_context h=1k tools=40``: a text turn over 1k short
  text messages and a surface of 40 tools, with ``build_context`` of the
  engine's manager wrapped by the host on the instance (it passes every
  keyword through, as a guest-view filter that finds nothing to drop does,
  reading ``metadata`` of every message); the row ``... no read`` is the same
  wrapper that hands the history over without reading any message;
* ``host turn ...``: a whole short turn on the path a migration takes first -
  a provider written in Python (an async generator of ``LLMStreamEvent``s,
  a text delta every 7 characters with an ``await asyncio.sleep(0)`` between
  them) and a tool written in Python (``@tool``): a text answer of 2 000
  characters, and 10 rounds of one tool call each before a short answer.

A component that reaches a part of the wheel not built yet is
``unavailable`` with the stand-in that stopped it. The snapshot payload is
the reference's own ``engine.snapshot()`` (``bench/turn_bench.py``'s engine),
written once to ``target/bench-snapshot-payload-<pin>.json`` by a reference run;
the wheel reads it. ``--quick`` measures fewer repeats and drops h=8k.
"""
from __future__ import annotations

import argparse
import copy
import gc
import json
import logging
import platform
import statistics
import sys
import time
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
sys.path.insert(0, str(HERE))
import turn_bench  # noqa: E402

HISTORY_SIZES = (0, 1_000, 3_000, 8_000)
QUICK_SIZES = (0, 1_000, 3_000)
#: The histories of the ``persist history`` rows, in quick runs too: a live
#: session of a host reaches 10k messages.
PERSIST_SIZES = (1_000, 10_000)
#: The history of the rows over a history the host changed in place.
STAMPED_SIZE = 10_000
#: A window the 10k history fits in, so the turn compacts nothing.
TURN_WINDOW = 10_000_000
MESSAGE_CHARS = turn_bench.MESSAGE_CHARS
RESULT_EVERY = 3
#: Longer than the default stale limit, so a trim has something to cut.
RESULT_CHARS = 6_000
SNAPSHOT_HISTORY = 3_000
_PIN = dict(line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
            if "=" in line and not line.startswith("#"))["commit"].strip()
#: Keyed by the pin: another pin's engine writes another snapshot.
PAYLOAD = ROOT / "target" / f"bench-snapshot-payload-{_PIN[:12]}.json"
PROMPTS = ROOT / "export" / "gate" / "golden" / "prompts.jsonl"


def is_wheel() -> bool:
    try:
        import protocore._rs  # noqa: F401, PLC0415
    except ImportError:
        return False
    return True


def _history(size: int) -> list:
    from protocore.contracts.types import (Message, MessageRole, TextBlock, ToolResultBlock,  # noqa: PLC0415
                                           ToolUseBlock)

    out = []
    for i in range(size):
        if i % RESULT_EVERY == 1:
            out.append(Message(role=MessageRole.assistant,
                               content_blocks=[ToolUseBlock(tool_call_id=f"c{i}", name="Read",
                                                            arguments_json=json.dumps({"path": f"f{i}.txt"}))]))
        elif i % RESULT_EVERY == 2:
            out.append(Message(role=MessageRole.tool,
                               content_blocks=[ToolResultBlock(tool_call_id=f"c{i - 1}",
                                                               content=f"line {i}\n" * (RESULT_CHARS // 8))]))
        else:
            out.append(Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"m{i} " + "x" * MESSAGE_CHARS)],
                               metadata={"k": i, "nested": {"a": [1, 2, 3]}}))
    return out


def _measure(name: str, repeat: int, call) -> dict:
    row: dict[str, Any] = {"name": name, "unit": "ms"}
    try:
        call()
        samples = []
        for _ in range(repeat):
            started = time.perf_counter()
            call()
            samples.append((time.perf_counter() - started) * 1e3)
    except BaseException as exc:  # noqa: BLE001 - a component that cannot run says why
        if isinstance(exc, KeyboardInterrupt):
            raise
        row["unavailable"] = turn_bench._why(exc)
        return row
    samples.sort()
    row.update(median=statistics.median(samples), p95=samples[max(0, round(0.95 * len(samples)) - 1)],
               n=len(samples))
    return row


def _request_rows(repeat: int, sizes: tuple[int, ...]) -> list[dict]:
    from protocore.contracts.runtime_constants import LoopConstants  # noqa: PLC0415
    from protocore.runtime.context.compaction import estimate_history_tokens_uncalibrated  # noqa: PLC0415
    from protocore.runtime.query import build_llm_request  # noqa: PLC0415
    from protocore.runtime.request_budget import estimate_request_prompt_tokens  # noqa: PLC0415

    rc = LoopConstants(model_context_window=turn_bench.CONTEXT_WINDOW)
    rows = []
    for size in sizes:
        history = _history(size)

        def build(history=history) -> None:
            request = build_llm_request(model="bench-model", messages=history, max_tokens=1024)
            estimate_request_prompt_tokens(request, rc)

        rows.append(_measure(f"request build h={size}", repeat, build))
        rows.append(_measure(f"estimate history h={size}", repeat,
                             lambda history=history: estimate_history_tokens_uncalibrated(history, rc)))
    return rows


def _trim_rows(repeat: int, sizes: tuple[int, ...]) -> list[dict]:
    from protocore.contracts.runtime_constants import LoopConstants  # noqa: PLC0415
    from protocore.prompts import bundled_prompt_provider  # noqa: PLC0415
    from protocore.runtime.stale_result_trim import trim_stale_results  # noqa: PLC0415

    # The trim is off by default; on, every stale result over the limit is cut.
    rc = LoopConstants(model_context_window=turn_bench.CONTEXT_WINDOW, tool_result_stale_trim_enabled=True)
    prompts = bundled_prompt_provider()
    rows = []
    for size in sizes:
        history = _history(size)
        row = _measure(f"trim stale results h={size}", repeat,
                       lambda history=history: trim_stale_results(history, rc, prompts))
        if "unavailable" not in row:
            row["note"] = f"cut {len(trim_stale_results(history, rc, prompts)[1])} results"
        rows.append(row)
    return rows


def snapshot_payload() -> dict:
    if PAYLOAD.exists():
        return json.loads(PAYLOAD.read_text(encoding="utf-8"))
    if is_wheel():
        raise RuntimeError(f"{PAYLOAD.relative_to(ROOT)} is missing: run the reference first")
    api = turn_bench._api()
    engine, _ = turn_bench._engine(api, SNAPSHOT_HISTORY)
    snapshot = engine.snapshot()
    for index, message in enumerate(snapshot["history"]):
        if index % RESULT_EVERY == 0:
            message["role"] = "tool"
            message["content_blocks"] = [{"kind": "tool_result", "tool_call_id": f"c{index}",
                                          "content": "r" * 200, "canonical_ref": None,
                                          "path": None, "images": []}]
    PAYLOAD.parent.mkdir(parents=True, exist_ok=True)
    PAYLOAD.write_text(json.dumps(snapshot), encoding="utf-8")
    return snapshot


def _snapshot_rows(repeat: int) -> list[dict]:
    from protocore.contracts.snapshot import migrate_snapshot  # noqa: PLC0415

    try:
        payload = snapshot_payload()
    except RuntimeError as exc:
        return [{"name": f"migrate snapshot v{v}", "unit": "ms", "unavailable": str(exc)} for v in (11, 10, 1)]
    v10 = {**copy.deepcopy(payload), "schema_version": 10}
    for message in v10["history"]:
        for block in message["content_blocks"]:
            block.pop("images", None)
    v1 = copy.deepcopy(v10)
    del v1["schema_version"]
    return [_measure("migrate snapshot v11", repeat, lambda: migrate_snapshot(payload)),
            _measure("migrate snapshot v10", repeat, lambda: migrate_snapshot(v10)),
            _measure("migrate snapshot v1", repeat, lambda: migrate_snapshot(v1))]


def _model_rows(repeat: int) -> list[dict]:
    from protocore.contracts.types import Message  # noqa: PLC0415

    history = _history(SNAPSHOT_HISTORY)
    dumped = [m.model_dump(mode="json") for m in history]
    return [_measure(f"model_dump h={SNAPSHOT_HISTORY}", repeat,
                     lambda: [m.model_dump(mode="json") for m in history]),
            _measure(f"model_validate h={SNAPSHOT_HISTORY}", repeat,
                     lambda: [Message.model_validate(d) for d in dumped])]


def _prompt_rows(repeat: int) -> list[dict]:
    from protocore.prompts import bundled_prompt_provider  # noqa: PLC0415

    cases = []
    for line in PROMPTS.read_text(encoding="utf-8").splitlines():
        case = json.loads(line)
        if case.get("corpus") == "recorded" and case.get("files") is None and case.get("registry") is None \
                and "ok" in (case.get("expect") or {}):
            cases.append((case["name"], case.get("context") or {}))
    provider = bundled_prompt_provider()
    leader = [c for c in cases if c[0] == "leader_system"]

    def render(chosen) -> None:
        for name, context in chosen:
            provider.render(name, copy.copy(context))

    return [_measure(f"render prompts ({len(cases)} cases)", repeat, lambda: render(cases)),
            _measure(f"render leader_system ({len(leader)} cases)", repeat, lambda: render(leader))]


#: The short turns of ``host turn``: (name, tool rounds, characters of the answer).
HOST_TURNS = (("host turn text 2000 chars", 0, 2_000), ("host turn 10 tool rounds", 10, 200))


def _host_turn_rows(repeat: int) -> list[dict]:
    import asyncio  # noqa: PLC0415

    from protocore import ToolContext, ToolResult, tool  # noqa: PLC0415
    from protocore.contracts.llm import ILLMProvider, LLMResponse, LLMStreamEvent  # noqa: PLC0415
    from protocore.contracts.runtime_constants import LoopConstants  # noqa: PLC0415
    from protocore.contracts.types import Message, MessageRole, TextBlock  # noqa: PLC0415
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig  # noqa: PLC0415
    found = turn_bench.adapters()
    InMemoryBlobStore = found.InMemoryBlobStore
    InMemoryEventStream = found.InMemoryEventStream
    InMemoryHookManager = found.InMemoryHookManager
    InMemorySkillStore = found.InMemorySkillStore
    InMemoryToolRegistry = found.InMemoryToolRegistry

    class Provider(ILLMProvider):
        def __init__(self, rounds: int, chars: int) -> None:
            self.rounds = rounds
            self.chars = chars
            self.calls = 0

        async def stream_with_tools(self, request):
            self.calls += 1
            yield LLMStreamEvent(name="message_start", payload={})
            if self.calls <= self.rounds:
                cid = f"call_{self.calls}"
                args = {"a": self.calls, "b": 1}
                yield LLMStreamEvent(name="tool_use_start", payload={"tool_call_id": cid, "tool_name": "add"})
                yield LLMStreamEvent(name="tool_use_input_delta",
                                     payload={"tool_call_id": cid, "partial_input_json": json.dumps(args)})
                yield LLMStreamEvent(name="tool_use_stop", payload={"tool_call_id": cid, "final_input": args})
                yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "tool_use"})
                return
            text = "x" * self.chars
            yield LLMStreamEvent(name="content_block_start", payload={"kind": "text"})
            for i in range(0, len(text), 7):
                yield LLMStreamEvent(name="content_block_delta", payload={"text": text[i:i + 7]})
                await asyncio.sleep(0)
            yield LLMStreamEvent(name="content_block_stop", payload={})
            yield LLMStreamEvent(name="message_stop", payload={"stop_reason": "end_turn",
                                                                "usage": {"input_tokens": 10, "output_tokens": 5}})

        async def complete_structured(self, request, schema):
            raise NotImplementedError

        async def complete_text(self, request) -> LLMResponse:
            raise NotImplementedError

    @tool(name="add", description="Add two integers.")
    async def add(context: ToolContext, a: int, b: int) -> ToolResult:
        return ToolResult(tool_call_id="x", content=str(a + b))

    def turn(rounds: int, chars: int) -> None:
        registry = InMemoryToolRegistry()
        registry.register(add())
        engine = QueryEngine(
            config=QueryEngineConfig(run_id="bench", tenant_id="t", session_id="s", model_name="bench-model",
                                     rc=LoopConstants(model_context_window=200_000)),
            llm_provider=Provider(rounds, chars), tool_registry=registry, event_stream=InMemoryEventStream(),
            hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())

        async def drive() -> None:
            async for event in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
                event.type  # noqa: B018 - a host reads every event

        asyncio.run(drive())

    return [_measure(name, repeat, lambda rounds=rounds, chars=chars: turn(rounds, chars))
            for name, rounds, chars in HOST_TURNS]


def _persist_rows(repeat: int) -> list[dict]:
    """One round's hand-over of the history to a session store that writes a row per message.

    The store is a host's: ``persist_history_delta`` on the engine, writing
    ``delta.appended`` (or ``delta.history`` on a rewrite) as one JSON row per
    message and stamping each message it wrote in its metadata, in place, as
    a host labels the rows it stored. A round is the host adding one message
    by assigning the history its own objects plus the new one, then
    ``persist_history(engine)``: an append writes one row, a rewrite all of
    them. ``note`` counts the calls handed over as rewrites.
    """
    from protocore.contracts.types import Message, MessageRole, TextBlock  # noqa: PLC0415
    from protocore.runtime.history_persist import persist_history  # noqa: PLC0415

    rows = []
    for size in PERSIST_SIZES:
        engine = _bench_engine()
        stored: list[str] = []
        rewrites = {"n": 0}

        def write(eng, delta, stored=stored, rewrites=rewrites) -> None:
            if delta.rewritten:
                rewrites["n"] += 1
                stored.clear()
            for message in delta.history if delta.rewritten else delta.appended:
                message.metadata.setdefault("host.run_id", "bench")
                stored.append(message.model_dump_json())

        engine.persist_history_delta = write
        engine.history = _history(size)
        persist_history(engine)  # the run's first hand-over is a rewrite
        rewrites["n"] = 0
        counter = {"i": 0}

        def round_(engine=engine, counter=counter) -> None:
            counter["i"] += 1
            added = Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"round {counter['i']}")])
            engine.history = [*engine.history, added]
            persist_history(engine)

        row = _measure(f"persist history h={size // 1000}k", repeat, round_)
        if "unavailable" not in row:
            row["note"] = f"rewrites={rewrites['n']}/{counter['i']} rows={len(stored)}"
        rows.append(row)
    return rows


def _stamped_rows(repeat: int) -> list[dict]:
    """What a history whose every message the host changed in place costs to assign and to run a turn over.

    A host that labels the rows it stored (``message.metadata.setdefault``)
    leaves every message of a long session changed in place. ``assign
    stamped history h=10k``: the host assigning the history its own objects
    plus one new message (``engine.history = [*engine.history, m]``), as it
    does when it builds an engine for a run. ``text turn h=10k``: a whole
    text turn over a history of 10k short text messages, plain and stamped
    (the pin's turn takes seconds there, so this row runs at most 5 times).
    """
    import asyncio  # noqa: PLC0415

    from protocore.contracts.types import Message, MessageRole, TextBlock  # noqa: PLC0415
    found = turn_bench.adapters()
    InMemoryLLMProvider = found.InMemoryLLMProvider

    def texts(size: int) -> list:
        return [Message(role=MessageRole.user if i % 2 == 0 else MessageRole.assistant,
                        content_blocks=[TextBlock(text=f"m{i} " + "x" * MESSAGE_CHARS)], metadata={"k": i})
                for i in range(size)]

    def stamp(engine) -> None:
        for message in engine.history:
            message.metadata.setdefault("host.run_id", "bench")

    rows = []
    engine = _bench_engine()
    engine.history = _history(STAMPED_SIZE)
    stamp(engine)
    counter = {"i": 0}

    def assign(engine=engine, counter=counter) -> None:
        counter["i"] += 1
        engine.history = [*engine.history, Message(role=MessageRole.user,
                                                   content_blocks=[TextBlock(text=f"round {counter['i']}")])]

    rows.append(_measure(f"assign stamped history h={STAMPED_SIZE // 1000}k", repeat, assign))
    for stamped in (False, True):
        llm = InMemoryLLMProvider()
        for _ in range(min(repeat, 5) + 1):
            llm.queue_response(text="answer")
        engine = _bench_engine(llm, window=TURN_WINDOW)
        engine.history = texts(STAMPED_SIZE)
        if stamped:
            stamp(engine)
        runs = {"n": 0}

        def turn(engine=engine, runs=runs) -> None:
            async def drive() -> None:
                if runs["n"]:
                    engine.rearm()
                runs["n"] += 1
                async for event in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
                    event.type  # noqa: B018 - a host reads every event

            asyncio.run(drive())

        name = f"text turn h={STAMPED_SIZE // 1000}k" + (" stamped" if stamped else "")
        rows.append(_measure(name, min(repeat, 5), turn))
    return rows


#: The histories of the ``... live queues`` rows.
QUEUE_SIZES = (1_000, 3_000)


def _queue_rows(repeat: int) -> list[dict]:
    """A turn with the live-control queues held as the host's own lists.

    The host assigns a plain list to each queue (``engine._steer_queue =
    []``, ``engine._follow_up_queue = []``) and keeps it as the queue; the
    turns are ``turn_bench.py``'s text turn and turn with one tool call over
    the same history, so each row reads beside the turn of the same name
    without the queues.
    """
    import asyncio  # noqa: PLC0415

    api = turn_bench._api()
    rows = []
    for size in QUEUE_SIZES:
        for name, tool in ((f"turn text h={size} live queues", False),
                           (f"turn one tool call h={size} live queues", True)):
            def turn(size=size, tool=tool) -> float:
                tools = [turn_bench._tool_class(api, 0.0)("Noop")] if tool else None
                engine, llm = turn_bench._engine(api, size, tools)
                engine._steer_queue = []
                engine._follow_up_queue = []
                if tool:
                    llm.queue_tool_call_response(tool_call_id="toolu_bench", tool_name="Noop", tool_input={})
                llm.queue_scripted_stream(turn_bench._text_stream(api, turn_bench.TEXT_DELTAS))
                seconds, _ = asyncio.run(turn_bench._drain(engine, turn_bench._user(api)))
                return seconds * 1e3

            # Timed as turn_bench times the rows of the same name: the turn
            # alone, a full collection before each sample and outside it.
            measured = turn_bench._measure(name, "ms", repeat, turn)
            row: dict[str, Any] = {"name": name, "unit": "ms"}
            if measured.unavailable:
                row["unavailable"] = measured.unavailable
            else:
                samples = sorted(measured.samples)
                row.update(median=statistics.median(samples),
                           p95=samples[max(0, round(0.95 * len(samples)) - 1)], n=len(samples))
            rows.append(row)
    return rows


#: The history and the tool surface of the ``host build_context`` row.
HOST_BUILD_SIZE = 1_000
HOST_BUILD_TOOLS = 40


def _host_build_rows(repeat: int) -> list[dict]:
    """A text turn whose every request is built by a ``build_context`` the host wrapped.

    The wrapper is a host's that keeps a guest's private messages out of the
    request and finds none here: what the row measures is the hand-over of
    the history and the surface to the host, the read of every message's
    ``metadata`` and the read-back of its bundle. ``... no read`` is the
    same wrapper handing the history over as it is, without reading a
    message: the two rows differ by what a read of ``metadata`` costs.
    """
    import asyncio  # noqa: PLC0415

    from protocore import ToolContext, ToolResult, tool  # noqa: PLC0415
    from protocore.contracts.types import Message, MessageRole, TextBlock  # noqa: PLC0415
    found = turn_bench.adapters()

    def made(index: int):
        @tool(name=f"tool_{index}", description=f"Tool number {index}: reads the record it is given.")
        async def one(context: ToolContext, path: str, limit: int = 10) -> ToolResult:
            return ToolResult(tool_call_id="x", content=path)

        return one()

    rows = []
    for reads in (True, False):
        llm = found.InMemoryLLMProvider()
        for _ in range(repeat + 1):
            llm.queue_response(text="answer")
        registry = found.InMemoryToolRegistry()
        for index in range(HOST_BUILD_TOOLS):
            registry.register(made(index))
        engine = _bench_engine(llm, window=TURN_WINDOW, registry=registry)
        engine.history = [Message(role=MessageRole.user if i % 2 == 0 else MessageRole.assistant,
                                  content_blocks=[TextBlock(text=f"m{i} " + "x" * MESSAGE_CHARS)], metadata={"k": i})
                          for i in range(HOST_BUILD_SIZE)]
        build = engine.context_manager.build_context
        seen = {"tools": 0}

        def build_context(*args, build=build, seen=seen, reads=reads, **options):
            if reads:
                options["history"] = [m for m in options["history"] if not m.metadata.get("private")]
            else:
                options["history"] = list(options["history"])
            seen["tools"] = len(options["tools"])
            return build(*args, **options)

        engine.context_manager.build_context = build_context
        runs = {"n": 0}

        def turn(engine=engine, runs=runs) -> None:
            async def drive() -> None:
                if runs["n"]:
                    engine.rearm()
                runs["n"] += 1
                async for event in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="go")])):
                    event.type  # noqa: B018 - a host reads every event

            asyncio.run(drive())

        row = _measure(f"text turn host build_context h={HOST_BUILD_SIZE // 1000}k tools={HOST_BUILD_TOOLS}"
                       + ("" if reads else " no read"), repeat, turn)
        if "unavailable" not in row:
            row["note"] = f"handed tools={seen['tools']}"
        rows.append(row)
    return rows


def _bench_engine(llm=None, window: int = 200_000, registry=None):
    from protocore.contracts.runtime_constants import LoopConstants  # noqa: PLC0415
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig  # noqa: PLC0415
    found = turn_bench.adapters()
    InMemoryBlobStore = found.InMemoryBlobStore
    InMemoryEventStream = found.InMemoryEventStream
    InMemoryHookManager = found.InMemoryHookManager
    InMemoryLLMProvider = found.InMemoryLLMProvider
    InMemorySkillStore = found.InMemorySkillStore
    InMemoryToolRegistry = found.InMemoryToolRegistry

    return QueryEngine(
        config=QueryEngineConfig(run_id="bench", tenant_id="t", session_id="s", model_name="bench-model",
                                 rc=LoopConstants(model_context_window=window)),
        llm_provider=llm if llm is not None else InMemoryLLMProvider(),
        tool_registry=registry if registry is not None else InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())


def _collector_rows(repeat: int) -> list[dict]:
    """What a full collection costs with a history of 3k messages alive, and how many objects it walks.

    The turn's measurements keep a collection out of their timing
    (``turn_bench._measure``); this row is where its cost is seen, beside the
    pin's. ``gc tracked objects`` is a count, not a time.
    """
    history = _history(SNAPSHOT_HISTORY)
    gc.collect()
    tracked = {"name": f"gc tracked objects h={SNAPSHOT_HISTORY}", "unit": "objects",
               "median": float(len(gc.get_objects())), "p95": float(len(gc.get_objects())), "n": 1}
    row = _measure(f"gc full collect h={SNAPSHOT_HISTORY}", repeat, gc.collect)
    del history
    return [row, tracked]


def run(repeat: int, quick: bool) -> list[dict]:
    sizes = QUICK_SIZES if quick else HISTORY_SIZES
    rows: list[dict] = []
    for part in (lambda: _request_rows(repeat, sizes), lambda: _trim_rows(repeat, sizes),
                 lambda: _snapshot_rows(repeat), lambda: _model_rows(repeat), lambda: _prompt_rows(repeat),
                 lambda: _host_turn_rows(max(repeat, 9)), lambda: _persist_rows(repeat),
                 lambda: _stamped_rows(repeat), lambda: _queue_rows(repeat), lambda: _host_build_rows(repeat),
                 lambda: _collector_rows(repeat)):
        started = time.perf_counter()
        try:
            got = part()
        except BaseException as exc:  # noqa: BLE001 - an import of a stand-in module
            if isinstance(exc, KeyboardInterrupt):
                raise
            got = [{"name": "?", "unit": "ms", "unavailable": turn_bench._why(exc)}]
        rows += got
        print(f"progress    {', '.join(r['name'] for r in got)[:90]} in {time.perf_counter() - started:.1f} s",
              flush=True)
    return rows


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repeat", type=int, default=7)
    parser.add_argument("--quick", action="store_true")
    parser.add_argument("--json", help="write every number here")
    args = parser.parse_args()
    logging.disable(logging.WARNING)
    impl = "wheel" if is_wheel() else "reference"
    config = {"impl": impl, "python": platform.python_version(), "repeat": args.repeat, "quick": args.quick,
              "sizes": list(QUICK_SIZES if args.quick else HISTORY_SIZES), "message_chars": MESSAGE_CHARS,
              "result_chars": RESULT_CHARS, "result_every": RESULT_EVERY}
    print("== components " + impl + " ==")
    print("config      " + " ".join(f"{k}={v}" for k, v in config.items()))
    rows = run(args.repeat, args.quick)
    for row in rows:
        if "unavailable" in row:
            print(f"  {row['name']:<34} unavailable: {row['unavailable']}")
        else:
            print(f"  {row['name']:<34} median={row['median']:10.3f} p95={row['p95']:10.3f} ms n={row['n']} "
                  f"{row.get('note', '')}")
    if args.json:
        Path(args.json).write_text(json.dumps({"config": config, "results": rows}, indent=1), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
