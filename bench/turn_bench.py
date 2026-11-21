# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Before/after benchmarks of the agent turn: the same scenarios on the reference and on the wheel.

Run it with the interpreter of the implementation it measures:

    target/gate/venv-reference/bin/python bench/turn_bench.py --impl reference   # R
    target/gate/venv-wheel/bin/python bench/turn_bench.py --impl wheel --lane native   # N
    target/gate/venv-wheel/bin/python bench/turn_bench.py --impl wheel --lane compat   # C

``--impl`` is checked against what is imported (the reference has no
``protocore._rs``, the wheel has). Every scenario runs ``--repeat`` times
(default 5) after one warm-up; the median and the 95th percentile are
printed. A scenario that reaches a part of the wheel not built yet prints
``unavailable`` with the stand-in that stopped it, and the run goes on.

Scenarios (the in-memory adapters of the pin; the provider takes no time):

1. ``turn``: one turn against a history of 0 / 1 000 / 3 000 messages
   (about 400 characters each, metadata with a nested dict), a text answer
   of 200 deltas and a turn with one tool call; from the first ``__anext__``
   to ``StopAsyncIteration``;
2. ``deltas``: one text answer of 10 000 deltas through ``async for``;
   events per second;
3. ``parallel``: one batch of 8 parallel-safe Python ``async`` tools that
   sleep 50 ms, and of 8 no-op tools (cost per call);
4. ``lag``: a 1 ms asyncio ticker on the same loop during the text turn on
   3 000 messages: the largest and the 99th-percentile lateness; and the
   longest time one callback held the loop, without the time the kernel kept
   the loop's thread off the CPU (``LoopHold``; Linux);
5. ``snapshot``: the first and a repeated ``engine.snapshot()`` on 3 000
   messages, and the size of its JSON; for the repeated call also how many
   collections the interpreter started inside it, and, in a series of its
   own with the collector held off around the measured call only, the call's
   own cost without a collection;
6. ``memory``: the anonymous resident memory (``RssAnon`` of
   ``/proc/self/status``: heap, stacks, what the process allocated) after the
   3 000-message history is built and after 20 more turns, one run each
   (``engine.rearm()`` between them, as a host starts the next run of a
   conversation), in a fresh interpreter. That is the figure the target judges.
   The total resident set (``rss``) and its file part (``RssFile``: pages of
   ``_rs.so`` and the other mapped files, which move with the layout of the
   code in the library, not with what the turn allocates) are printed beside it
   and judge nothing;
7. ``held``: the text turn and the turn with a tool call on 3 000 and
   10 000 messages whose host has read ``.metadata`` of every one of them
   and let it go, or keeps all of them, and the longest time one callback
   held the loop meanwhile (``LoopHold``).
   A dict a message handed out can be changed in place, so the wheel looks
   at the messages that may have changed whenever code of the host ran
   before the turn reads on (``docs/native/engine-surface.md``, "A message
   changed in place"): the most a host can make that cost. On the reference
   the read changes nothing.

Pin the run to fixed cores (``taskset -c 2-5 …``) and use the
``performance`` governor where there is one; the configuration block prints
the affinity and the governor it ran with.

The block at the end lists eight criteria with what was measured beside a
target; four are the owner's (``APPROVED``), the rest proposals. This script
measures; ``bench/bench_gate.py`` judges the approved ones.
``--json`` writes everything measured to a file.
"""
from __future__ import annotations

import argparse
import asyncio
import gc
import inspect
import json
import logging
import os
import platform
import statistics
import subprocess
import sys
import time
import types
from dataclasses import dataclass, field
from typing import Any

HISTORY_SIZES = (0, 1_000, 3_000)
# The held scenario: either side of the length from which a turn is polled
# by the runtime alone (``PROTOCORE_RT_INLINE_MAX_HISTORY``, 3 072).
HELD_SIZES = (3_000, 10_000)
MESSAGE_CHARS = 400
TEXT_DELTAS = 200
STREAM_DELTAS = 10_000
PARALLEL_TOOLS = 8
TOOL_SLEEP_SECONDS = 0.05
TICK_SECONDS = 0.001
MEMORY_TURNS = 20
# A window large enough that no history of these sizes compacts: the turn,
# not compaction, is what is measured.
CONTEXT_WINDOW = 4_000_000
# Targets printed beside the numbers. The owner approved four of them
# (APPROVED; bench/baseline.json holds them with the reference's numbers);
# the others are proposals.
APPROVED = ("history_growth", "loop_lag", "repeated_snapshot", "memory")
TARGETS = {
    "history_growth": "turn <= 5 ms at every history size: constant, not growing with the history",
    "faster_than_reference": "N faster than R at every history size; >= 5x at 3k",
    "loop_lag": "no callback holds the event loop longer than 2 ms during the turn at 3k",
    "delta_throughput": "drive() + native provider >= 100 000 deltas/s; Python async for on N >= R; C >= 0.5 x R",
    "parallel_tools": "8 x native sleep 50 ms <= 70 ms; 8 x Python async sleep 50 ms <= 70 ms; 8 x native CPU 20 ms on 4 workers <= 60 ms",
    "python_tool_cost": "no-op Python tool on C <= 100 us p50 per call",
    "repeated_snapshot": "repeated snapshot at 3k <= 5 ms",
    "memory": "anonymous memory (RssAnon) after 20 runs within +-10% of RssAnon after the history (no growth from run to run)",
}


@dataclass
class Result:
    name: str
    unit: str
    samples: list[float] = field(default_factory=list)
    note: str = ""
    unavailable: str = ""
    #: Turns the scenario ran for this row, the warm-up included, and how far
    #: the runtime's ``drives_native`` / ``drives_total`` moved meanwhile
    #: (``None`` on the reference). The row measured the native turn only
    #: when both moved by exactly ``turns``.
    turns: int = 0
    drives_native: int | None = None
    drives_total: int | None = None
    #: A row that runs no turn (the snapshot): whether the call it measures
    #: is the extension's code, not a Python function.
    native_code: bool | None = None

    def count_drives_of(self, other: "Result") -> None:
        self.turns, self.drives_native, self.drives_total = other.turns, other.drives_native, other.drives_total

    def row(self) -> str:
        if self.unavailable:
            return f"  {self.name:<34} unavailable: {self.unavailable}"
        med = statistics.median(self.samples)
        p95 = sorted(self.samples)[max(0, round(0.95 * len(self.samples)) - 1)]
        drives = "" if self.drives_native is None else \
            f" drives native/total {self.drives_native}/{self.drives_total} of {self.turns} turns"
        return (f"  {self.name:<34} median={med:12.3f} p95={p95:12.3f} {self.unit:<10} n={len(self.samples)}"
                f"{drives} {self.note}")

    def median(self) -> float | None:
        return None if self.unavailable or not self.samples else statistics.median(self.samples)


def _why(exc: BaseException) -> str:
    seen = exc
    while seen is not None:
        if type(seen).__name__ == "UnbuiltError":
            return str(seen).split(":", 1)[0]
        seen = seen.__cause__ or seen.__context__
    return f"{type(exc).__name__}: {str(exc)[:120]}"


# --- the pieces of a run ---------------------------------------------------------


# The lane of this run (``--lane``): which in-memory adapters a turn is built with.
LANE = "native"


def adapters(lane: str | None = None) -> Any:
    """The module the six in-memory adapters of a turn come from.

    The wheel's native lane builds the turn with the extension's native twins
    (``protocore._rs._testing``), the provider, blob store and event stream of
    which the engine takes as its native ports: the turn without the cost of a
    Python test double, which is what the targets judge. The reference and the
    wheel's compat lane use the pin's Python adapters of
    ``protocore.tests_support.adapters``, which the wheel ships as they are.
    """
    if (lane or LANE) == "native":
        try:
            import protocore._rs  # noqa: F401, PLC0415
        except ImportError:
            pass  # the reference: its Python adapters are the turn's
        else:
            # A wheel without its twins would measure the Python doubles
            # under the native lane's targets: refused, not swapped.
            try:
                import protocore._rs._testing as native  # noqa: PLC0415
            except ImportError as exc:
                raise RuntimeError(
                    "the native lane needs the wheel's native twins of the adapters "
                    "(protocore._rs._testing); this wheel has none: build it with the gate "
                    "features, or run --lane compat") from exc
            return native
    import protocore.tests_support.adapters as python  # noqa: PLC0415
    return python


def _api():
    from protocore.contracts.llm import LLMStreamEvent
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.tools import Tool, ToolContext  # noqa: F401
    from protocore.contracts.types import (Message, MessageRole, StopReason, TextBlock, ToolDefinition,
                                           ToolParameterSchema, ToolResult)
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    found = adapters()
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider, InMemorySkillStore, \
        InMemoryToolRegistry = (getattr(found, name) for name in (
            "InMemoryBlobStore", "InMemoryEventStream", "InMemoryHookManager", "InMemoryLLMProvider",
            "InMemorySkillStore", "InMemoryToolRegistry"))
    return locals()


def _text_stream(api: dict, deltas: int) -> list:
    ev = api["LLMStreamEvent"]
    out = [ev(name="message_start", payload={}), ev(name="content_block_start", payload={"kind": "text"})]
    out += [ev(name="content_block_delta", payload={"text": "tok ", "kind": "text"}) for _ in range(deltas)]
    out += [ev(name="content_block_stop", payload={}),
            ev(name="message_stop", payload={"stop_reason": api["StopReason"].end_turn.value})]
    return out


def _tool_class(api: dict, sleep: float):
    tool_base, definition, schema, result = (api["Tool"], api["ToolDefinition"], api["ToolParameterSchema"],
                                             api["ToolResult"])

    class BenchTool(tool_base):  # type: ignore[misc, valid-type]
        is_concurrent_safe = True
        is_destructive = False

        def __init__(self, name: str) -> None:
            self._name = name

        @property
        def name(self) -> str:
            return self._name

        @property
        def definition(self):
            return definition(name=self._name, description="bench", parameters=schema(properties={}))

        async def invoke(self, context, arguments: dict[str, Any]):
            if sleep:
                await asyncio.sleep(sleep)
            return result(tool_call_id="", content="ok")

    return BenchTool


def _engine(api: dict, history: int, tools: list | None = None):
    llm = api["InMemoryLLMProvider"]()
    registry = api["InMemoryToolRegistry"]()
    for tool in tools or ():
        registry.register(tool)
    engine = api["QueryEngine"](
        config=api["QueryEngineConfig"](run_id="bench", tenant_id="bench", account_id="bench", session_id="bench",
                                        model_name="bench-model",
                                        rc=api["LoopConstants"](model_context_window=CONTEXT_WINDOW)),
        llm_provider=llm, tool_registry=registry, event_stream=api["InMemoryEventStream"](),
        hook_manager=api["InMemoryHookManager"](), skill_store=api["InMemorySkillStore"](),
        blob_store=api["InMemoryBlobStore"]())
    role, block, message = api["MessageRole"], api["TextBlock"], api["Message"]
    for i in range(history):
        engine.history.append(message(role=role.user if i % 2 == 0 else role.assistant,
                                      content_blocks=[block(text=f"m{i} " + "x" * MESSAGE_CHARS)],
                                      metadata={"k": i, "nested": {"a": [1, 2, 3]}}))
    return engine, llm


def _user(api: dict, text: str = "go"):
    return api["Message"](role=api["MessageRole"].user, content_blocks=[api["TextBlock"](text=text)])


async def _drain(engine, message) -> tuple[float, int]:
    count = 0
    started = time.perf_counter()
    async for _ in engine.run(message):
        count += 1
    return time.perf_counter() - started, count


# --- scenarios -------------------------------------------------------------------


def _drives() -> tuple[int, int] | None:
    """``(drives_native, drives_total)`` of the wheel's runtime; ``None`` on the reference."""
    try:
        import protocore._rs as rs  # noqa: PLC0415
    except ImportError:
        return None
    try:
        info = rs.runtime_info()
        return int(info["drives_native"]), int(info["drives_total"])
    except Exception:  # noqa: BLE001 - a runtime without the counters
        return None


def _native_code(obj: Any, name: str) -> bool:
    """Whether ``type(obj).name`` is the extension's method, not Python code."""
    attr = inspect.getattr_static(type(obj), name, None)
    return attr is not None and not isinstance(attr, (types.FunctionType, staticmethod, classmethod, property)) \
        and type(attr).__name__ in ("method_descriptor", "builtin_function_or_method")


def _measure(name: str, unit: str, repeat: int, once, note: str = "", turns_per_call: int = 1) -> Result:
    """``once()`` after a warm-up, ``repeat`` times; each call runs
    ``turns_per_call`` turns, which the drive counters must account for.

    The collector is emptied (``gc.collect()``) before every call and outside
    its timing, as ``timeit`` keeps it out of the measurement: a sample is
    the cost of the call, not of a full collection the process's earlier
    allocations happened to trigger inside it. What a full collection costs
    is measured on its own (``gc full collect`` in ``components.py``, the
    wheel against the pin)."""
    result = Result(name, unit, note=note)
    before = _drives()
    calls = 0
    try:
        gc.collect()
        once()  # warm-up
        calls += 1
        for _ in range(repeat):
            gc.collect()
            result.samples.append(once())
            calls += 1
    except BaseException as exc:  # noqa: BLE001 - a scenario that cannot run says why
        if isinstance(exc, KeyboardInterrupt):
            raise
        result.unavailable = _why(exc)
    after = _drives()
    result.turns = calls * turns_per_call
    if before is not None and after is not None:
        result.drives_native, result.drives_total = after[0] - before[0], after[1] - before[1]
    return result


def scenario_turn(api: dict, repeat: int) -> list[Result]:
    out = []
    for size in HISTORY_SIZES:
        def text_turn(size=size) -> float:
            engine, llm = _engine(api, size)
            llm.queue_scripted_stream(_text_stream(api, TEXT_DELTAS))
            seconds, _ = asyncio.run(_drain(engine, _user(api)))
            return seconds * 1e3

        out.append(_measure(f"turn text h={size}", "ms", repeat, text_turn))

        def tool_turn(size=size) -> float:
            engine, llm = _engine(api, size, [_tool_class(api, 0.0)("Noop")])
            llm.queue_tool_call_response(tool_call_id="toolu_bench", tool_name="Noop", tool_input={})
            llm.queue_scripted_stream(_text_stream(api, TEXT_DELTAS))
            seconds, _ = asyncio.run(_drain(engine, _user(api)))
            return seconds * 1e3

        out.append(_measure(f"turn one tool call h={size}", "ms", repeat, tool_turn))
    return out


def scenario_deltas(api: dict, repeat: int) -> list[Result]:
    def once() -> float:
        engine, llm = _engine(api, 0)
        llm.queue_scripted_stream(_text_stream(api, STREAM_DELTAS))
        seconds, events = asyncio.run(_drain(engine, _user(api)))
        return events / seconds

    return [_measure(f"async for {STREAM_DELTAS} deltas", "events/s", repeat, once)]


def scenario_parallel(api: dict, repeat: int) -> list[Result]:
    out = []
    for label, sleep in (("8 x python async sleep 50 ms", TOOL_SLEEP_SECONDS), ("8 x no-op python tool", 0.0)):
        def once(sleep=sleep) -> float:
            tool = _tool_class(api, sleep)
            tools = [tool(f"T{i}") for i in range(PARALLEL_TOOLS)]
            engine, llm = _engine(api, 0, tools)
            llm.queue_multi_tool_call_response(tool_calls=[(f"toolu_{i}", f"T{i}", {}) for i in range(PARALLEL_TOOLS)])
            llm.queue_scripted_stream(_text_stream(api, 1))
            seconds, _ = asyncio.run(_drain(engine, _user(api)))
            return seconds * 1e3 if sleep else seconds * 1e6 / PARALLEL_TOOLS

        unit = "ms turn" if sleep else "us/call"
        out.append(_measure(label, unit, repeat, once, note="whole turn" if sleep else "whole turn / calls"))
    return out


class LoopHold:
    """The longest time one callback of the running loop held its thread.

    From a callback's start to its end, minus the time the kernel kept the
    thread waiting on a run queue (``run_delay`` in
    ``/proc/thread-self/schedstat``): the loop's blocking, not the machine's
    load. ``None`` where there is no schedstat.
    """

    PATH = "/proc/thread-self/schedstat"

    def __init__(self) -> None:
        self.worst_ns = 0
        self._fd = os.open(self.PATH, os.O_RDONLY) if os.path.exists(self.PATH) else None
        self._run = asyncio.events.Handle._run

    def _queued(self) -> int:
        os.lseek(self._fd, 0, os.SEEK_SET)
        return int(os.read(self._fd, 128).split()[1])

    def __enter__(self) -> "LoopHold":
        if self._fd is None:
            return self
        run, queued, hold = self._run, self._queued, self

        def timed(handle):
            wall, waited = time.perf_counter_ns(), queued()
            try:
                return run(handle)
            finally:
                held = (time.perf_counter_ns() - wall) - (queued() - waited)
                if held > hold.worst_ns:
                    hold.worst_ns = held

        asyncio.events.Handle._run = timed
        return self

    def __exit__(self, *exc) -> None:
        asyncio.events.Handle._run = self._run
        # The callback that leaves the block is still timed; the descriptor
        # is closed when the object goes.

    def __del__(self) -> None:
        if self._fd is not None:
            os.close(self._fd)


def scenario_lag(api: dict, repeat: int) -> list[Result]:
    lags: list[float] = []
    holds: list[float] = []

    def once() -> float:
        engine, llm = _engine(api, HISTORY_SIZES[-1])
        llm.queue_scripted_stream(_text_stream(api, TEXT_DELTAS))

        async def main() -> float:
            late: list[float] = []
            stop = asyncio.Event()

            async def ticker() -> None:
                while not stop.is_set():
                    planned = time.perf_counter() + TICK_SECONDS
                    await asyncio.sleep(TICK_SECONDS)
                    late.append(max(0.0, time.perf_counter() - planned))

            task = asyncio.create_task(ticker())
            with LoopHold() as hold:
                await _drain(engine, _user(api))
            stop.set()
            await task
            lags.extend(late)
            holds.append(hold.worst_ns / 1e6)
            return max(late) * 1e3 if late else 0.0

        return asyncio.run(main())

    worst = _measure("ticker lag max h=3000", "ms", repeat, once)
    p99 = Result("ticker lag p99 h=3000", "ms")
    p99.count_drives_of(worst)
    if worst.unavailable:
        p99.unavailable = worst.unavailable
    elif lags:
        p99.samples = [sorted(lags)[int(0.99 * (len(lags) - 1))] * 1e3]
    held = Result("loop hold max h=3000", "ms", note="longest callback, run-queue wait left out")
    held.count_drives_of(worst)
    if worst.unavailable:
        held.unavailable = worst.unavailable
    elif not os.path.exists(LoopHold.PATH):
        held.unavailable = "no /proc/thread-self/schedstat"
    else:
        held.samples = holds[1:] or holds  # the warm-up is the first
    return [worst, p99, held]


#: Collections the interpreter started since the counter was set up.
_COLLECTIONS: list[int] = []


def _count_collection(phase: str, _info: dict) -> None:
    if phase == "start":
        _COLLECTIONS.append(1)


def _collections_started() -> int:
    return len(_COLLECTIONS)


def scenario_snapshot(api: dict, repeat: int) -> list[Result]:
    holder: dict[str, Any] = {}

    def first() -> float:
        engine, _ = _engine(api, HISTORY_SIZES[-1])
        started = time.perf_counter()
        snap = engine.snapshot()
        seconds = time.perf_counter() - started
        holder["engine"], holder["bytes"] = engine, len(json.dumps(snap, default=str))
        holder["native"] = _native_code(engine, "snapshot")
        return seconds * 1e3

    collections: list[int] = []

    def again() -> float:
        engine = holder["engine"]
        started_collections = _collections_started()
        started = time.perf_counter()
        engine.snapshot()
        seconds = time.perf_counter() - started
        collections.append(_collections_started() - started_collections)
        return seconds * 1e3

    def without_collection() -> float:
        # A series of its own: the collector is held off around the measured
        # call only, so the row is the call's own cost. The main series
        # (``again``) leaves the collector alone.
        engine = holder["engine"]
        gc.disable()
        try:
            started = time.perf_counter()
            engine.snapshot()
            return (time.perf_counter() - started) * 1e3
        finally:
            gc.enable()

    # No turn runs here: the rows are native when the snapshot called is
    # the extension's and nothing was driven meanwhile.
    out = [_measure("snapshot first h=3000", "ms", repeat, first, turns_per_call=0)]
    if "engine" in holder:
        _COLLECTIONS.clear()
        gc.callbacks.append(_count_collection)
        try:
            out.append(_measure("snapshot repeated h=3000", "ms", repeat, again, turns_per_call=0))
        finally:
            gc.callbacks.remove(_count_collection)
        # The warm-up's count is the first; the samples are the measured calls.
        count = Result("snapshot collections per call h=3000", "count")
        count.samples = [float(c) for c in collections[1:]] or [float(c) for c in collections]
        out.append(count)
        out.append(_measure("snapshot repeated without collection h=3000", "ms", repeat, without_collection,
                            turns_per_call=0))
    else:
        out += [Result(name, unit, unavailable=out[0].unavailable)
                for name, unit in (("snapshot repeated h=3000", "ms"),
                                   ("snapshot collections per call h=3000", "count"),
                                   ("snapshot repeated without collection h=3000", "ms"))]
    for row in out:
        row.native_code = holder.get("native", False)
    size = Result("snapshot json h=3000", "bytes")
    if "bytes" in holder:
        size.samples = [float(holder["bytes"])]
    else:
        size.unavailable = out[0].unavailable
    return out + [size]


def _rss_bytes() -> int:
    with open("/proc/self/statm", encoding="ascii") as f:
        return int(f.read().split()[1]) * os.sysconf("SC_PAGE_SIZE")


class MemoryUnavailable(RuntimeError):
    """The process cannot say how much anonymous memory it holds (not Linux, or no ``RssAnon``)."""


def _status_kib(field_name: str, text: str) -> int:
    for line in text.splitlines():
        if line.startswith(field_name + ":"):
            parts = line.split()
            if len(parts) != 3 or parts[2] != "kB" or not parts[1].isdigit():
                raise MemoryUnavailable(f"/proc/self/status: {field_name} is not '<n> kB': {line!r}")
            return int(parts[1])
    raise MemoryUnavailable(f"/proc/self/status has no {field_name} line (needs Linux 4.5 or later)")


def memory_fields(status_path: str = "/proc/self/status") -> dict[str, int]:
    """What the process holds, in bytes: ``anon`` (``RssAnon``, the figure the memory target judges),
    ``file`` (``RssFile``) and ``rss`` (the total of ``/proc/self/statm``), the last two for the report.

    Refuses loudly - ``MemoryUnavailable`` - where the figure is not there; a
    zero would be a target passed on nothing.
    """
    try:
        with open(status_path, encoding="ascii") as f:
            text = f.read()
    except OSError as exc:
        raise MemoryUnavailable(f"cannot read {status_path}: {exc}") from exc
    return {"anon": _status_kib("RssAnon", text) * 1024, "file": _status_kib("RssFile", text) * 1024,
            "rss": _rss_bytes()}


def memory_child() -> None:
    """One fresh interpreter: memory after the history, after the turns (JSON on stdout)."""
    logging.disable(logging.WARNING)
    api = _api()
    out: dict[str, Any] = {"turns": MEMORY_TURNS}
    before = _drives()
    try:
        engine, llm = _engine(api, HISTORY_SIZES[-1])
        out["after_history"] = memory_fields()
        for turn in range(MEMORY_TURNS):
            if turn:
                engine.rearm()  # the next run of the same conversation, as a host starts it
            llm.queue_scripted_stream(_text_stream(api, TEXT_DELTAS))
            asyncio.run(_drain(engine, _user(api)))
        out["after_turns"] = memory_fields()
    except BaseException as exc:  # noqa: BLE001
        out["unavailable"] = _why(exc)
    after = _drives()
    if before is not None and after is not None:
        out["drives"] = [after[0] - before[0], after[1] - before[1]]
    print(json.dumps(out))


def scenario_memory(api: dict, repeat: int) -> list[Result]:
    """Anonymous memory (judged), the file part and the total (reported), after the history and after the turns."""
    rows = {(kind, when): Result(f"rss {kind + ' ' if kind != 'total' else ''}after "
                                 f"{'history' if when == 'history' else f'{MEMORY_TURNS} turns'} h=3000", "MiB")
            for kind in ("anon", "file", "total") for when in ("history", "turns")}
    a, b = rows[("anon", "history")], rows[("anon", "turns")]
    counted: list[list[int] | None] = []
    for _ in range(max(1, min(repeat, 3))):
        proc = subprocess.run([sys.executable, __file__, "--memory-child", "--lane", LANE], capture_output=True,
                              text=True)
        try:
            data = json.loads(proc.stdout.strip().splitlines()[-1])
        except (ValueError, IndexError):
            data = {"unavailable": f"the child exited {proc.returncode}: {proc.stderr.strip()[-160:]}"}
        if "unavailable" in data:
            for row in rows.values():
                row.unavailable = data["unavailable"]
            break
        for (kind, when), row in rows.items():
            field_name = {"total": "rss"}.get(kind, kind)
            row.samples.append(data["after_" + when][field_name] / 2**20)
        a.turns += data["turns"]
        counted.append(data.get("drives"))
    # Each child counts its own turns; the parent's counters do not see them.
    if counted and all(drives is not None for drives in counted):
        a.drives_native = sum(drives[0] for drives in counted)
        a.drives_total = sum(drives[1] for drives in counted)
    for row in rows.values():
        if row is not a:
            row.count_drives_of(a)
    return list(rows.values())


def scenario_held(api: dict, repeat: int) -> list[Result]:
    out: list[Result] = []

    def turn(size: int, tool: bool, keep: bool, holds: list[float]) -> float:
        tools = [_tool_class(api, 0.0)("Noop")] if tool else None
        engine, llm = _engine(api, size, tools)
        # Read every message's metadata, and either let it go (a renderer, a
        # persister) or keep it (a host that holds an alias of each).
        kept = [message.metadata for message in engine.history]
        if not keep:
            kept.clear()
        if tool:
            llm.queue_tool_call_response(tool_call_id="toolu_bench", tool_name="Noop", tool_input={})
        llm.queue_scripted_stream(_text_stream(api, TEXT_DELTAS))

        async def main() -> float:
            with LoopHold() as held:
                seconds, _ = await _drain(engine, _user(api))
            holds.append(held.worst_ns / 1e6)
            return seconds * 1e3

        took = asyncio.run(main())
        del kept
        return took

    for size in HELD_SIZES:
        for keep, how in ((False, "every metadata read"), (True, "every metadata kept")):
            for tool, kind in ((False, "text"), (True, "one tool call")):
                holds: list[float] = []
                timed = _measure(f"turn {kind} h={size}, {how}", "ms", repeat,
                                 lambda size=size, tool=tool, keep=keep, holds=holds: turn(size, tool, keep, holds))
                worst = Result(f"loop hold max {kind} h={size}, {how}", "ms",
                               note="longest callback, run-queue wait left out")
                worst.count_drives_of(timed)
                if timed.unavailable:
                    worst.unavailable = timed.unavailable
                elif not os.path.exists(LoopHold.PATH):
                    worst.unavailable = "no /proc/thread-self/schedstat"
                else:
                    worst.samples = holds[1:] or holds  # the warm-up is the first
                out += [timed, worst]
    return out


SCENARIOS = {"turn": scenario_turn, "deltas": scenario_deltas, "parallel": scenario_parallel, "lag": scenario_lag,
             "snapshot": scenario_snapshot, "memory": scenario_memory, "held": scenario_held}


def _config(impl: str, lane: str) -> dict:
    import protocore

    info: dict[str, Any] = {"impl": impl, "lane": lane, "python": platform.python_version(),
                            "machine": platform.machine(), "cpus": os.cpu_count(),
                            "affinity": len(os.sched_getaffinity(0)), "protocore": protocore.__file__,
                            "version": getattr(protocore, "__version__", "?")}
    try:
        import protocore._rs as rs  # noqa: F401
        info["extension"] = rs.__file__
        info["upstream_commit"] = getattr(rs, "UPSTREAM_COMMIT", "?")
        info["tokio_workers"] = os.environ.get("PROTOCORE_TOKIO_WORKERS", "default")
    except ImportError:
        info["extension"] = None
    info["adapters"] = adapters(lane).__name__
    governor = "/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor"
    info["governor"] = open(governor, encoding="ascii").read().strip() if os.path.exists(governor) else "n/a"
    return info


def _native_drives() -> int | None:
    """``drives_native`` of the wheel's runtime; ``None`` on the reference."""
    try:
        import protocore._rs as rs  # noqa: PLC0415
    except ImportError:
        return None
    try:
        return int(rs.runtime_info()["drives_native"])
    except Exception:  # noqa: BLE001 - a runtime without the counter
        return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--impl", choices=("reference", "wheel"), required=False)
    parser.add_argument("--lane", choices=("native", "compat"), default="native",
                        help="wheel only: the extension's native twins of the adapters, or the pin's Python ones")
    parser.add_argument("--repeat", type=int, default=5)
    parser.add_argument("--only", action="append", choices=sorted(SCENARIOS))
    parser.add_argument("--json", help="write every measured number here")
    parser.add_argument("--memory-child", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    global LANE
    LANE = args.lane
    if args.memory_child:
        memory_child()
        return 0
    if args.impl is None:
        parser.error("--impl is required")
    config = _config(args.impl, args.lane if args.impl == "wheel" else "-")
    if (config["extension"] is None) != (args.impl == "reference"):
        raise SystemExit(f"--impl {args.impl}, but protocore here is {config['protocore']} "
                         f"(extension: {config['extension']}): run it with that implementation's interpreter")
    if args.impl == "wheel" and args.lane == "compat":
        print("note: the compat lane uses the pin's Python adapters of protocore.tests_support, as the reference")
    label = {"reference": "R", "wheel": "N" if args.lane == "native" else "C"}[args.impl]
    print(f"== turn bench {label} ==")
    for key, value in config.items():
        print(f"config      {key}={value}")
    print(f"config      repeat={args.repeat} history={HISTORY_SIZES} message_chars={MESSAGE_CHARS} "
          f"text_deltas={TEXT_DELTAS} stream_deltas={STREAM_DELTAS}")
    # The runtime's diagnostics go to the log; printing them would be measured.
    logging.disable(logging.WARNING)
    api = _api()
    drives_before = _native_drives()
    results: list[Result] = []
    for name in args.only or list(SCENARIOS):
        started = time.perf_counter()
        part = SCENARIOS[name](api, args.repeat)
        results += part
        print(f"progress    {name} done in {time.perf_counter() - started:.1f} s", flush=True)
    by_name = {r.name: r for r in results}
    drives = _native_drives()
    # How many turns of this process the native loop drove (the memory
    # scenario's children are not counted): a turn measured on the wheel
    # whose engine is not native yet measures the Python loop.
    config["native_drives"] = None if drives is None or drives_before is None else drives - drives_before
    print(f"config      native_drives={config['native_drives']}")
    print(f"\n== results {label} ==")
    for r in results:
        print(r.row())

    def m(name: str) -> str:
        r = by_name.get(name)
        if r is None:
            return "not run"
        value = r.median()
        return f"{value:.3f} {r.unit}" if value is not None else f"unavailable ({r.unavailable})"

    t0, t3 = by_name.get("turn text h=0"), by_name.get("turn text h=3000")
    growth = (f"{t3.median() - t0.median():.3f} ms" if t0 and t3 and t0.median() is not None
              and t3.median() is not None else "unavailable")
    measured = {
        "history_growth": "turn text " + ", ".join(f"h={s}: {m(f'turn text h={s}')}" for s in HISTORY_SIZES)
                          + f"; t(3k) - t(0) = {growth}",
        "faster_than_reference": "turn text " + ", ".join(f"h={s}: {m(f'turn text h={s}')}" for s in HISTORY_SIZES),
        "loop_lag": f"hold max {m('loop hold max h=3000')}; ticker lag max {m('ticker lag max h=3000')}, "
                    f"p99 {m('ticker lag p99 h=3000')}",
        "delta_throughput": f"async for {m(f'async for {STREAM_DELTAS} deltas')}; drive()/native provider: not in this lane yet",
        "parallel_tools": f"8 x python async sleep: {m('8 x python async sleep 50 ms')}; native tools: not in this lane yet",
        "python_tool_cost": f"no-op python tool {m('8 x no-op python tool')}",
        "repeated_snapshot": f"repeated snapshot {m('snapshot repeated h=3000')} (first {m('snapshot first h=3000')})",
        "memory": f"anon {m('rss anon after history h=3000')} after history, "
                  f"{m(f'rss anon after {MEMORY_TURNS} turns h=3000')} after turns; "
                  f"(reported only: file {m('rss file after history h=3000')} -> "
                  f"{m(f'rss file after {MEMORY_TURNS} turns h=3000')}, total {m('rss after history h=3000')} -> "
                  f"{m(f'rss after {MEMORY_TURNS} turns h=3000')})",
    }
    print(f"\n== criteria {label} (measured; bench/bench_gate.py judges the approved ones) ==")
    for key in TARGETS:
        kind = "target (approved)" if key in APPROVED else "target (proposed)"
        print(f"  {key:<22} {measured[key]}\n  {'':<22} {kind}: {TARGETS[key]}")
    if args.json:
        with open(args.json, "w", encoding="utf-8") as f:
            json.dump({"label": label, "config": config,
                       "results": [r.__dict__ for r in results], "criteria": measured}, f, indent=1)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
