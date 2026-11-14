# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Fifty turns, a snapshot as JSON, and the run continued by another process.

The first process converses for fifty turns (tools included), writes
``engine.snapshot()`` as plain JSON and the history it holds, and exits from
the test's point of view. A second interpreter - ``PROTOCORE_E2E_RESUME_PYTHON``
when set, so a snapshot of one installation can be resumed by another - builds
a new engine with the same collaborators, resumes from the file, and must
hold the same history block for block; then it takes one more turn on it,
and the request it sends carries the whole conversation.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from protocore.runtime.loop_state import LoopState

from _fake_server import FakeOpenAIServer
from _harness import build_run, close_provider, history_digest, make_provider

TURNS = 50
HERE = Path(__file__).resolve().parent

CHILD = r"""
import asyncio, json, sys
sys.path.insert(0, sys.argv[1])
from _harness import build_run, close_provider, history_digest, make_provider, implementation
from protocore.runtime.loop_state import LoopState

async def main(path, kind, base_url, out):
    data = json.loads(open(path, encoding="utf-8").read())
    if kind == "native" and implementation() == "pin":
        kind = "python"
    provider = make_provider(kind, base_url)
    run = build_run(provider, run_id=data["run_id"], session_id=data["session_id"])
    await run.engine.resume_from_snapshot(data["snapshot"])
    resumed = history_digest(run.history())
    state_after_resume = run.engine.state.value
    await run.turn(data["next_prompt"])
    await close_provider(provider)
    json.dump({"resumed": resumed, "state_after_resume": state_after_resume,
               "state": run.engine.state.value, "messages": len(run.history()),
               "implementation": implementation(),
               "last": history_digest(run.history())[-1]}, open(out, "w", encoding="utf-8"))

asyncio.run(main(*sys.argv[2:6]))
"""


async def _converse_and_resume(provider_kind: str, base_url: str, tmp_path: Path, prompt) -> dict[str, object]:
    provider = make_provider(provider_kind, base_url)
    run = build_run(provider, run_id="run-resume", session_id="sess-resume")
    try:
        for index in range(TURNS):
            await run.turn(prompt(index))
            assert run.engine.state is LoopState.COMPLETED, index
    finally:
        await close_provider(provider)
    snapshot = run.engine.snapshot()
    path = tmp_path / "snapshot.json"
    path.write_text(json.dumps({
        "snapshot": snapshot, "run_id": "run-resume", "session_id": "sess-resume",
        "next_prompt": prompt(TURNS),
    }), encoding="utf-8")
    out = tmp_path / "resumed.json"
    python = os.environ.get("PROTOCORE_E2E_RESUME_PYTHON") or sys.executable
    child = subprocess.run(
        [python, "-c", CHILD, str(HERE), str(path), provider_kind, base_url, str(out)],
        capture_output=True, text=True, timeout=600,
    )
    assert child.returncode == 0, child.stderr[-4000:]
    resumed = json.loads(out.read_text(encoding="utf-8"))
    original = [list(item) for item in history_digest(run.history())]
    return {"original": original, "snapshot_bytes": path.stat().st_size, **resumed}


async def test_fifty_turns_resumed_in_another_process(provider_kind: str, tmp_path: Path, record) -> None:
    with FakeOpenAIServer(tool_every=4) as server:
        seen = await _converse_and_resume(provider_kind, server.base_url, tmp_path, lambda i: f"resume turn {i}")
        last_body = server.bodies[-1]
    record(provider=provider_kind, source="fake", messages=len(seen["original"]),
           snapshot_bytes=seen["snapshot_bytes"], resumer=seen["implementation"],
           same_history=seen["resumed"] == seen["original"], state=seen["state"])
    assert seen["resumed"] == seen["original"]
    assert seen["state"] == LoopState.COMPLETED.value
    assert seen["messages"] > len(seen["original"])
    # The continued turn's request carries the first turn of the first process.
    assert "resume turn 0" in json.dumps(last_body["messages"])
    assert "resume turn 50" in json.dumps(last_body["messages"][-1])


@pytest.mark.live
async def test_fifty_live_turns_resumed_in_another_process(
    provider_kind: str, live_url: str, tmp_path: Path, record
) -> None:
    seen = await _converse_and_resume(
        provider_kind, live_url, tmp_path,
        lambda i: (f"Use the Calc tool to compute {1000 + i}*7, reply with the number only." if i % 5 == 0
                   else f"Remember the token T{i}. Reply with 'ok {i}'.")
        if i < TURNS else "Which token did I ask you to remember at turn 1? Reply with the token only.",
    )
    answer = seen["last"][1]
    record(provider=provider_kind, source="live", messages=len(seen["original"]),
           snapshot_bytes=seen["snapshot_bytes"], resumer=seen["implementation"],
           same_history=seen["resumed"] == seen["original"], state=seen["state"], answer=answer)
    assert seen["resumed"] == seen["original"]
    assert seen["state"] == LoopState.COMPLETED.value
    assert "T1" in answer, answer
