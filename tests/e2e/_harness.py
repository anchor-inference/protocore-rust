# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What every end-to-end scenario builds a run from.

The scenarios drive ``QueryEngine`` the way a host does - through the
constructor, ``run``, ``stop``, ``answer_pending``, ``snapshot`` and
``resume_from_snapshot`` - over a real OpenAI-compatible endpoint (a model
server, or the in-process fake of ``_fake_server``). Nothing here reads a
private attribute of the engine, so the same file runs on the upstream
package and on this wheel.

Two providers are compared where the wheel has both:

* ``python`` - ``protocore.providers.openai_compat.OpenAICompatibleProvider``,
  the adapter the upstream package ships;
* ``native`` - ``protocore.native.openai.NativeOpenAICompatibleProvider``,
  the wheel's HTTP client (absent upstream: those parameters are skipped).
"""
from __future__ import annotations

import ast
import asyncio
import gc
import operator
import os
import resource
import time
from collections.abc import Sequence
from dataclasses import dataclass, field
from typing import Any

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import (
    Message,
    MessageRole,
    TextBlock,
    ToolDefinition,
    ToolParameterSchema,
    ToolResult,
    ToolResultBlock,
    ToolUseBlock,
)
from protocore.providers.openai_compat import (
    EndpointSpec,
    OpenAICompatibleProvider,
    ProviderCapabilities,
    ThinkingDialect,
)
from protocore.runtime.events import EventType, TurnEvent
from protocore.runtime.loop_state import LoopState
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemorySkillStore,
    InMemoryToolRegistry,
)
from protocore.tools.ask_user import AskUserTool

try:  # the wheel's own HTTP client; the upstream package has none
    from protocore.native.openai import NativeOpenAICompatibleProvider
except ImportError:  # pragma: no cover - upstream
    NativeOpenAICompatibleProvider = None  # type: ignore[assignment,misc]

PROVIDER_KINDS = ("native", "python")
LIVE_MODEL = os.environ.get("PROTOCORE_LIVE_MODEL", "Qwen3.6")
LIVE_WINDOW = int(os.environ.get("PROTOCORE_LIVE_WINDOW", "65536"))


def implementation() -> str:
    """``wheel`` on this package, ``pin`` on the upstream one."""
    return "pin" if NativeOpenAICompatibleProvider is None else "wheel"


def make_provider(kind: str, base_url: str, *, name: str = "e2e", **spec: Any) -> Any:
    """One provider of ``kind`` over ``base_url``; thinking is sent as off."""
    spec.setdefault("capabilities", ProviderCapabilities(thinking=ThinkingDialect.chat_template))
    spec.setdefault("timeout_seconds", 180.0)
    endpoint = EndpointSpec(name=name, base_url=base_url, **spec)
    if kind == "python":
        return OpenAICompatibleProvider(endpoint)
    if kind == "native":
        if NativeOpenAICompatibleProvider is None:
            raise LookupError("the upstream package has no native provider")
        return NativeOpenAICompatibleProvider(endpoint)
    raise ValueError(kind)


async def close_provider(provider: Any) -> None:
    close = getattr(provider, "aclose", None)
    if close is not None:
        await close()


# ---------------------------------------------------------------------------
# Tools: a read, a computation, a listing, and the core's own AskUser
# ---------------------------------------------------------------------------

FILES: dict[str, str] = {
    f"notes/{index:02d}.txt": f"The code word of note {index} is {word}."
    for index, word in enumerate(
        ["amber", "birch", "cobalt", "dune", "ember", "fjord", "garnet", "harbor", "indigo", "juniper",
         "kelp", "lumen", "maple", "nectar", "onyx", "pine", "quartz", "raven", "sable", "tundra"]
    )
}


@dataclass
class _RecordingTool(Tool):
    calls: list[dict[str, Any]] = field(default_factory=list)

    def _record(self, arguments: dict[str, Any]) -> None:
        self.calls.append(dict(arguments))


@dataclass
class ReadFile(_RecordingTool):
    description: str = "Read a text file of the workspace. Arguments: path (for example notes/03.txt)."

    @property
    def name(self) -> str:
        return "ReadFile"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="ReadFile",
            description=self.description,
            parameters=ToolParameterSchema(properties={"path": {"type": "string"}}, required=["path"]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self._record(arguments)
        path = str(arguments.get("path", "")).strip().lstrip("./")
        if path not in FILES:
            return ToolResult(tool_call_id="", content=f"no such file: {path}", is_error=True)
        return ToolResult(tool_call_id="", content=FILES[path])


@dataclass
class ListFiles(_RecordingTool):
    @property
    def name(self) -> str:
        return "ListFiles"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="ListFiles",
            description="List the files of a workspace directory. Arguments: directory.",
            parameters=ToolParameterSchema(properties={"directory": {"type": "string"}}, required=["directory"]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self._record(arguments)
        directory = str(arguments.get("directory", "")).strip().strip("/")
        names = sorted(path for path in FILES if path.startswith(directory + "/"))
        return ToolResult(tool_call_id="", content="\n".join(names) or "(empty)")


_OPS = {
    ast.Add: operator.add, ast.Sub: operator.sub, ast.Mult: operator.mul,
    ast.FloorDiv: operator.floordiv, ast.Mod: operator.mod, ast.Pow: operator.pow,
    ast.Div: operator.truediv, ast.USub: operator.neg, ast.UAdd: operator.pos,
}


def evaluate(expression: str) -> float | int:
    """Integer arithmetic only: numbers, + - * / // % ** and parentheses."""

    def walk(node: ast.AST) -> float | int:
        if isinstance(node, ast.Expression):
            return walk(node.body)
        if isinstance(node, ast.Constant) and isinstance(node.value, int | float):
            return node.value
        if isinstance(node, ast.BinOp) and type(node.op) in _OPS:
            return _OPS[type(node.op)](walk(node.left), walk(node.right))
        if isinstance(node, ast.UnaryOp) and type(node.op) in _OPS:
            return _OPS[type(node.op)](walk(node.operand))
        raise ValueError(f"not arithmetic: {ast.dump(node)}")

    return walk(ast.parse(expression, mode="eval"))


@dataclass
class Calc(_RecordingTool):
    @property
    def name(self) -> str:
        return "Calc"

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name="Calc",
            description="Evaluate an arithmetic expression exactly. Arguments: expression (e.g. 17*23+4).",
            parameters=ToolParameterSchema(properties={"expression": {"type": "string"}}, required=["expression"]),
        )

    async def invoke(self, context: ToolContext, arguments: dict[str, Any]) -> ToolResult:
        self._record(arguments)
        try:
            return ToolResult(tool_call_id="", content=str(evaluate(str(arguments.get("expression", "")))))
        except (ValueError, SyntaxError, ZeroDivisionError) as exc:
            return ToolResult(tool_call_id="", content=f"cannot evaluate: {exc}", is_error=True)


def default_tools() -> list[Tool]:
    return [ReadFile(), Calc(), ListFiles(), AskUserTool()]


# ---------------------------------------------------------------------------
# The run
# ---------------------------------------------------------------------------


def live_rc(**overrides: Any) -> LoopConstants:
    values: dict[str, Any] = {"model_context_window": LIVE_WINDOW}
    values.update(overrides)
    return LoopConstants(**values)


def user(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


@dataclass
class Run:
    engine: QueryEngine
    tools: dict[str, Tool]
    provider: Any
    events: list[TurnEvent] = field(default_factory=list)
    #: The answers given to AskUser, in order.
    answered: list[str] = field(default_factory=list)

    async def turn(self, text: str | None, *, auto_answer: str = "blue", max_answers: int = 3) -> list[TurnEvent]:
        """One user turn; a pause on AskUser is answered with ``auto_answer``.

        A settled engine is re-armed first: a conversation is one engine that
        takes many turns on one history (``QueryEngine.rearm``).
        """
        if self.engine.is_terminal:
            self.engine.rearm()
        produced = [evt async for evt in self.engine.run(None if text is None else user(text))]
        for _ in range(max_answers):
            if self.engine.state is not LoopState.AWAITING:
                break
            pending = [p for p in self.engine.pending_interrupts if p.tool_name == "AskUser"]
            if not pending:
                break
            await self.engine.answer_pending(pending[0].tool_call_id, auto_answer)
            self.answered.append(auto_answer)
            produced.extend([evt async for evt in self.engine.run(None)])
        self.events.extend(produced)
        return produced

    def history(self) -> Sequence[Message]:
        return self.engine.history_snapshot()


def build_run(
    provider: Any,
    *,
    tools: Sequence[Tool] | None = None,
    rc: LoopConstants | None = None,
    run_id: str = "run-e2e",
    session_id: str = "sess-e2e",
    model_name: str = LIVE_MODEL,
    compaction_provider: Any | None = None,
    **config: Any,
) -> Run:
    registry = InMemoryToolRegistry()
    chosen = list(default_tools() if tools is None else tools)
    for tool in chosen:
        registry.register(tool)
    config.setdefault(
        "system_prompt_sections",
        ("You are a terse assistant in an automated test. Use the tools when asked; answer in one short line.",),
    )
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id=run_id,
            tenant_id="tenant-e2e",
            account_id="tenant-e2e",
            session_id=session_id,
            model_name=model_name,
            rc=rc or live_rc(),
            **config,
        ),
        llm_provider=provider,
        compaction_provider=compaction_provider,
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    return Run(engine=engine, tools={tool.name: tool for tool in chosen}, provider=provider)


# ---------------------------------------------------------------------------
# What a scenario asserts on
# ---------------------------------------------------------------------------


def texts(messages: Sequence[Message], role: MessageRole | None = None) -> list[str]:
    return [
        block.text
        for message in messages
        if role is None or message.role is role
        for block in message.content_blocks
        if isinstance(block, TextBlock)
    ]


def tool_pairs(messages: Sequence[Message]) -> tuple[list[str], list[str]]:
    uses = [b.tool_call_id for m in messages for b in m.content_blocks if isinstance(b, ToolUseBlock)]
    results = [b.tool_call_id for m in messages for b in m.content_blocks if isinstance(b, ToolResultBlock)]
    return uses, results


def history_digest(messages: Sequence[Message]) -> list[tuple[str, str]]:
    """Role and readable content of every block, in order: what a resume must keep."""
    out: list[tuple[str, str]] = []
    for message in messages:
        for block in message.content_blocks:
            if isinstance(block, TextBlock):
                out.append((message.role.value, "text:" + block.text))
            elif isinstance(block, ToolUseBlock):
                out.append((message.role.value, f"use:{block.tool_call_id}:{block.name}:{block.arguments_json}"))
            elif isinstance(block, ToolResultBlock):
                out.append((message.role.value, f"result:{block.tool_call_id}:{block.content}"))
            else:
                out.append((message.role.value, type(block).__name__))
    return out


def stop_reasons(events: Sequence[TurnEvent]) -> list[str]:
    return [str(evt.payload.get("stop_reason", "")) for evt in events if evt.type is EventType.MESSAGE_STOP]


def event_counts(events: Sequence[TurnEvent]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for evt in events:
        counts[evt.type.value] = counts.get(evt.type.value, 0) + 1
    return counts


# ---------------------------------------------------------------------------
# Process resources
# ---------------------------------------------------------------------------


def rss_anon_kib() -> int:
    with open("/proc/self/status", encoding="ascii") as fh:
        for line in fh:
            if line.startswith("RssAnon:"):
                return int(line.split()[1])
    return -1


def open_fds() -> int:
    return len(os.listdir("/proc/self/fd"))


def thread_count() -> int:
    return len(os.listdir("/proc/self/task"))


def live_tasks() -> int:
    return len([task for task in asyncio.all_tasks() if not task.done()])


@dataclass
class Sample:
    turn: int
    rss_anon_kib: int
    fds: int
    tasks: int
    threads: int
    seconds: float


def sample(turn: int, started: float) -> Sample:
    gc.collect()
    return Sample(turn, rss_anon_kib(), open_fds(), live_tasks(), thread_count(), time.perf_counter() - started)


def max_rss_kib() -> int:
    return resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
