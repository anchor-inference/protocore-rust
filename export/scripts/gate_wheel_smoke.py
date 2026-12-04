#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Smoke of an installed wheel: run in a clean venv where only the wheel and its dependencies are.

    python gate_wheel_smoke.py            # exit 0: the wheel imports and drives a native turn
    python gate_wheel_smoke.py --site DIR # the wheel was installed into DIR (uv pip install --target)

It needs nothing of this repository (the CI copies it into a manylinux
container, glibc 2.28, beside the wheel; on Windows and macOS it runs in a
fresh venv of the hosted runner, .github/workflows/platforms.yml). It checks that ``protocore`` and
``protocore._rs`` come from site-packages (not a checkout), that the
extension is the one shared object of the wheel, and that a text turn on
``InMemoryLLMProvider`` streams its deltas, ends with the assistant's text in
the history and was driven by the native engine (``runtime_info``:
``drives_native`` and ``drives_total`` each moved by one). One line per
check, then ``smoke PASS`` or ``smoke FAIL``.
"""
from __future__ import annotations

import argparse
import asyncio
import platform
import sys
import sysconfig
from pathlib import Path

DELTAS = 25


def _turn() -> tuple[int, str, dict]:
    from protocore import _rs
    from protocore.contracts.llm import LLMStreamEvent
    from protocore.contracts.types import Message, MessageRole, StopReason, TextBlock
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
                                                  InMemoryLLMProvider, InMemorySkillStore, InMemoryToolRegistry)

    llm = InMemoryLLMProvider()
    engine = QueryEngine(
        config=QueryEngineConfig(run_id="smoke", tenant_id="smoke", account_id="smoke", session_id="smoke",
                                 model_name="smoke-model"),
        llm_provider=llm, tool_registry=InMemoryToolRegistry(), event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())
    events = [LLMStreamEvent(name="message_start", payload={}),
              LLMStreamEvent(name="content_block_start", payload={"kind": "text"})]
    events += [LLMStreamEvent(name="content_block_delta", payload={"text": "tok ", "kind": "text"})
               for _ in range(DELTAS)]
    events += [LLMStreamEvent(name="content_block_stop", payload={}),
               LLMStreamEvent(name="message_stop", payload={"stop_reason": StopReason.end_turn.value})]
    llm.queue_scripted_stream(events)

    async def drain() -> int:
        count = 0
        async for _ in engine.run(Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])):
            count += 1
        return count

    before = _rs.runtime_info()
    count = asyncio.run(drain())
    after = _rs.runtime_info()
    last = engine.history[-1]
    text = "".join(getattr(block, "text", "") for block in last.content_blocks)
    moved = {k: after[k] - before[k] for k in ("drives_native", "drives_total")}
    return count, f"{getattr(last.role, 'value', last.role)}:{text}", moved


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--site", help="where the wheel is installed (default: this interpreter's site-packages)")
    args = parser.parse_args()
    problems: list[str] = []
    print(f"python      {platform.python_version()} {platform.machine()} libc {' '.join(platform.libc_ver())}")
    import protocore
    from protocore import _rs

    site = Path(args.site or sysconfig.get_paths()["purelib"]).resolve()
    for name, module in (("protocore", protocore), ("protocore._rs", _rs)):
        where = Path(module.__file__).resolve()
        print(f"module      {name} {where}")
        if site not in where.parents:
            problems.append(f"{name} is imported from {where}, not from site-packages {site}")
    # A stable-ABI extension is `_rs.abi3.so` on Linux and macOS; Windows names it `_rs.pyd`, without a tag (the
    # interpreter looks for no other name there).
    windows = sys.platform == "win32"
    so = sorted((site / "protocore").glob("_rs*.pyd" if windows else "_rs*.so"))
    if len(so) != 1 or Path(_rs.__file__).resolve() != so[0].resolve():
        problems.append(f"protocore/ holds {[p.name for p in so]}, the extension is {_rs.__file__}")
    elif so[0].name != ("_rs.pyd" if windows else "_rs.abi3.so"):
        problems.append(f"the extension {so[0].name} is not an abi3 module")
    count, last, moved = _turn()
    print(f"turn        {count} events; last message {last[:40]!r}...; runtime_info moved {moved}")
    if not last.startswith("assistant:") or last.count("tok") != DELTAS:
        problems.append(f"the turn did not leave the streamed text as the assistant's message: {last[:80]!r}")
    if moved != {"drives_native": 1, "drives_total": 1}:
        problems.append(f"the turn was not one native drive: {moved}")
    for line in problems:
        print(f"FAIL        {line}")
    print(f"smoke       {'FAIL' if problems else 'PASS'}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
