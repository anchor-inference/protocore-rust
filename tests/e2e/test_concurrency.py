# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Fifty engines on one event loop and one provider, ten turns each.

Every turn names its engine, and the fake server answers with the text of the
last user message it was sent, so a request or an answer that crossed from
one engine into another shows up as a foreign name. Half of the requests
call a tool, so the provider's connection pool is shared by requests of many
turns at once. A watchdog ends the process with every thread's stack if the
whole run does not finish: a deadlock fails loudly instead of hanging.

The latency of a turn is measured against a server that answers at once, so
it is the engine and the provider without a model.
"""
from __future__ import annotations

import asyncio
import faulthandler
import os
import re
import statistics
import time

import pytest

from protocore.contracts.types import MessageRole
from protocore.runtime.loop_state import LoopState

from _fake_server import FakeOpenAIServer, last_user_text
from _harness import build_run, close_provider, make_provider, texts, tool_pairs

ENGINES = 50
TURNS = 10
WATCHDOG_SECONDS = 300


@pytest.fixture
def watchdog(capsys):
    with capsys.disabled():
        stderr = os.dup(2)
    faulthandler.dump_traceback_later(WATCHDOG_SECONDS, exit=True, file=stderr)
    yield
    faulthandler.cancel_dump_traceback_later()
    os.close(stderr)


def _percentile(values: list[float], q: float) -> float:
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(round(q * (len(ordered) - 1))))]


async def _engines(provider, *, engines: int, turns: int, prompt) -> tuple[list, list[float], float]:
    runs = [build_run(provider, run_id=f"run-{e}", session_id=f"sess-{e}") for e in range(engines)]
    latencies: list[float] = []

    async def converse(e: int) -> None:
        for t in range(turns):
            t0 = time.perf_counter()
            await runs[e].turn(prompt(e, t))
            latencies.append(time.perf_counter() - t0)
            assert runs[e].engine.state is LoopState.COMPLETED, (e, t, runs[e].engine.state)

    started = time.perf_counter()
    await asyncio.gather(*(converse(e) for e in range(engines)))
    return runs, latencies, time.perf_counter() - started


async def test_fifty_engines_on_one_loop(provider_kind: str, watchdog, record) -> None:
    with FakeOpenAIServer(tool_every=2) as server:
        provider = make_provider(provider_kind, server.base_url)
        try:
            runs, latencies, wall = await _engines(
                provider, engines=ENGINES, turns=TURNS, prompt=lambda e, t: f"engine {e} turn {t}"
            )
        finally:
            await close_provider(provider)
        bodies = list(server.bodies)

    crossed = 0
    for e, run in enumerate(runs):
        history = run.history()
        users = texts(history, MessageRole.user)
        assert users == [f"engine {e} turn {t}" for t in range(TURNS)], (e, users)
        for answer in texts(history, MessageRole.assistant):
            named = re.findall(r"engine (\d+) ", answer)
            crossed += sum(1 for n in named if int(n) != e)
        uses, results = tool_pairs(history)
        assert uses == results, e
    for body in bodies:
        names = {m for m in re.findall(r"engine (\d+) turn", str(body.get("messages")))}
        assert len(names) == 1, names
    assert crossed == 0
    assert len(bodies) >= ENGINES * TURNS
    record(
        provider=provider_kind, engines=ENGINES, turns=TURNS, requests=len(bodies), wall_seconds=round(wall, 2),
        p50_ms=round(statistics.median(latencies) * 1000, 1), p95_ms=round(_percentile(latencies, 0.95) * 1000, 1),
        max_ms=round(max(latencies) * 1000, 1), turns_per_second=round(ENGINES * TURNS / wall, 1),
        last=last_user_text(bodies[-1]),
    )


@pytest.mark.live
async def test_fifty_engines_on_one_loop_against_the_model(provider_kind: str, live_url: str, watchdog, record) -> None:
    provider = make_provider(provider_kind, live_url)
    try:
        runs, latencies, wall = await _engines(
            provider, engines=ENGINES, turns=TURNS,
            prompt=lambda e, t: f"Engine {e}, turn {t}: reply with exactly 'E{e}T{t}' and nothing else.",
        )
    finally:
        await close_provider(provider)
    wrong = 0
    for e, run in enumerate(runs):
        history = run.history()
        users = texts(history, MessageRole.user)
        assert len(users) == TURNS and all(u.startswith(f"Engine {e},") for u in users), e
        answers = texts(history, MessageRole.assistant)
        mine = sum(1 for t in range(TURNS) if any(f"E{e}T{t}" in a for a in answers))
        wrong += TURNS - mine
        foreign = [a for a in answers for n in re.findall(r"E(\d+)T", a) if int(n) != e]
        assert not foreign, (e, foreign)
    record(
        provider=provider_kind, engines=ENGINES, turns=TURNS, wall_seconds=round(wall, 2), wrong_answers=wrong,
        p50_ms=round(statistics.median(latencies) * 1000, 1), p95_ms=round(_percentile(latencies, 0.95) * 1000, 1),
        max_ms=round(max(latencies) * 1000, 1),
    )
    assert wrong <= ENGINES * TURNS // 20
