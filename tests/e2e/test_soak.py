# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Two thousand turns in one process: memory, descriptors and tasks stay flat.

One provider serves every turn; a conversation is fifty turns on one engine,
then the engine is dropped and a new one starts, as a host serving many
sessions does (a single history of two thousand turns would grow by design).
Every hundred turns the process is sampled after a collection: ``RssAnon``
(the heap, without the extension's code pages), open descriptors, live
asyncio tasks and threads. After a warm-up the samples may not climb: a leak
of one object per turn is hundreds of kilobytes over the run, one descriptor
or task per turn is thousands.

``PROTOCORE_SOAK_TURNS`` changes the length; the table of samples goes to
``results.jsonl`` (``PROTOCORE_E2E_OUT``).
"""
from __future__ import annotations

import asyncio
import os
import time
from dataclasses import asdict

import pytest

from protocore.runtime.loop_state import LoopState

from _fake_server import FakeOpenAIServer
from _harness import Sample, build_run, close_provider, make_provider, max_rss_kib, sample

TURNS = int(os.environ.get("PROTOCORE_SOAK_TURNS", "2000"))
CONVERSATION = 50
EVERY = 100
#: Turns before the baseline sample: allocator pools, caches and the
#: extension's first-use state are in place by then.
WARMUP = 500
#: What the heap may grow by after the warm-up, in KiB, over the whole run.
RSS_SLACK_KIB = int(os.environ.get("PROTOCORE_SOAK_RSS_SLACK_KIB", "8192"))


async def _soak(provider, turns: int, prompt) -> tuple[list[Sample], int]:
    samples: list[Sample] = []
    started = time.perf_counter()
    run = None
    failures = 0
    for index in range(turns):
        if index % CONVERSATION == 0:
            run = build_run(provider, run_id=f"run-soak-{index // CONVERSATION}")
        assert run is not None
        await run.turn(prompt(index))
        if run.engine.state is not LoopState.COMPLETED:
            failures += 1
        if (index + 1) % EVERY == 0:
            if (index + 1) % CONVERSATION == 0:
                run = None
            samples.append(sample(index + 1, started))
    return samples, failures


def _verdict(samples: list[Sample]) -> dict[str, object]:
    base = next((s for s in samples if s.turn >= WARMUP), samples[len(samples) // 2])
    tail = [s for s in samples if s.turn >= base.turn]
    return {
        "rss_base_kib": base.rss_anon_kib,
        "rss_last_kib": samples[-1].rss_anon_kib,
        "rss_growth_kib": max(s.rss_anon_kib for s in tail) - base.rss_anon_kib,
        "fds_range": [min(s.fds for s in tail), max(s.fds for s in tail)],
        "tasks_range": [min(s.tasks for s in tail), max(s.tasks for s in tail)],
        "threads_range": [min(s.threads for s in tail), max(s.threads for s in tail)],
    }


#: Threads come from bounded pools that start lazily (asyncio's default
#: executor resolves names, at most 32 threads; the runtime's blocking pool):
#: they may be started late in the run, never past the pools' size.
THREADS_CEILING = 96


def _check(verdict: dict[str, object]) -> None:
    assert verdict["rss_growth_kib"] <= RSS_SLACK_KIB, verdict
    for key in ("fds_range", "tasks_range"):
        low, high = verdict[key]  # type: ignore[misc]
        assert high - low <= 2, (key, verdict)
    assert verdict["threads_range"][1] <= THREADS_CEILING, verdict  # type: ignore[index]


async def test_two_thousand_turns_on_a_fake_server(provider_kind: str, record) -> None:
    with FakeOpenAIServer(tool_every=3, keep_bodies=8) as server:
        provider = make_provider(provider_kind, server.base_url)
        try:
            samples, failures = await _soak(provider, TURNS, lambda i: f"soak turn {i}")
        finally:
            await close_provider(provider)
        requests = server.requests()
        await asyncio.sleep(0)
    verdict = _verdict(samples)
    record(provider=provider_kind, source="fake", turns=TURNS, requests=requests, failures=failures,
           max_rss_kib=max_rss_kib(), **verdict, samples=[asdict(s) for s in samples])
    assert failures == 0
    _check(verdict)


@pytest.mark.live
async def test_two_thousand_turns_against_the_model(provider_kind: str, live_url: str, record) -> None:
    turns = int(os.environ.get("PROTOCORE_SOAK_LIVE_TURNS", str(TURNS)))
    provider = make_provider(provider_kind, live_url)
    try:
        samples, failures = await _soak(
            provider, turns, lambda i: f"Turn {i}. Reply with the number {i} and nothing else."
        )
    finally:
        await close_provider(provider)
    verdict = _verdict(samples)
    record(provider=provider_kind, source="live", turns=turns, failures=failures, max_rss_kib=max_rss_kib(),
           **verdict, samples=[asdict(s) for s in samples])
    assert failures == 0
    _check(verdict)
