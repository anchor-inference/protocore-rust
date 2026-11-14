# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Thousands of turns in one process: memory, descriptors and tasks stay flat.

One provider serves every turn; a conversation is fifty turns on one engine,
then the engine is dropped and a new one starts, as a host serving many
sessions does (a single history of two thousand turns would grow by design).
Every hundred turns the process is sampled after a collection: ``RssAnon``
(the heap, without the extension's code pages), open descriptors, live
asyncio tasks and threads. After a warm-up the heap may not climb: the slope
of ``RssAnon`` over the samples after it (least squares) stays under half a
kibibyte per turn, which a leak of one small object per turn already
exceeds; descriptors and tasks may not grow at all. The warm-up is long
because the allocator's arenas fill for thousands of turns before they
level off (a plateau, not a leak: 20 000 turns add a few bytes per turn
over the last 10 000).

``PROTOCORE_SOAK_TURNS`` and ``PROTOCORE_SOAK_WARMUP`` change the length and
the warm-up, ``PROTOCORE_SOAK_RSS_SLOPE_KIB`` the slope allowed; the table of
samples goes to ``results.jsonl`` (``PROTOCORE_E2E_OUT``).
"""
from __future__ import annotations

import asyncio
import contextlib
import logging
import os
import time
from dataclasses import asdict

import pytest

from protocore.runtime.loop_state import LoopState

from _fake_server import FakeOpenAIServer
from _harness import Sample, build_run, close_provider, make_provider, max_rss_kib, sample

TURNS = int(os.environ.get("PROTOCORE_SOAK_TURNS", "8000"))
CONVERSATION = 50
EVERY = 100
#: Turns before the samples the slope is fitted to: allocator arenas, caches
#: and the extension's first-use state are in place by then.
WARMUP = int(os.environ.get("PROTOCORE_SOAK_WARMUP", "5000"))
#: What the heap may grow by per turn after the warm-up, in KiB (the slope
#: of a least-squares line through the samples).
RSS_SLOPE_KIB = float(os.environ.get("PROTOCORE_SOAK_RSS_SLOPE_KIB", "0.5"))


@contextlib.contextmanager
def _records_not_kept():
    """pytest's log capture keeps every record of the test (a WARNING of each
    turn is a kibibyte a turn the library does not hold): its handlers are
    taken off the root logger for the soak, and the records still go through
    logging to every other handler."""
    root = logging.getLogger()
    kept = [h for h in root.handlers if type(h).__module__.startswith("_pytest")]
    for handler in kept:
        root.removeHandler(handler)
    try:
        yield
    finally:
        for handler in kept:
            root.addHandler(handler)


async def _soak(provider, turns: int, prompt) -> tuple[list[Sample], int]:
    with _records_not_kept():
        return await _soak_turns(provider, turns, prompt)


async def _soak_turns(provider, turns: int, prompt) -> tuple[list[Sample], int]:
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


def _slope(points: list[tuple[int, int]]) -> float:
    """KiB per turn of the least-squares line through ``(turn, rss)``."""
    n = len(points)
    mean_x = sum(x for x, _ in points) / n
    mean_y = sum(y for _, y in points) / n
    spread = sum((x - mean_x) ** 2 for x, _ in points)
    return sum((x - mean_x) * (y - mean_y) for x, y in points) / spread if spread else 0.0


def _verdict(samples: list[Sample]) -> dict[str, object]:
    warmup = WARMUP if samples[-1].turn - WARMUP >= 10 * EVERY else samples[-1].turn // 2
    tail = [s for s in samples if s.turn >= warmup]
    base = tail[0]
    return {
        "warmup": warmup,
        "rss_base_kib": base.rss_anon_kib,
        "rss_last_kib": samples[-1].rss_anon_kib,
        "rss_growth_kib": max(s.rss_anon_kib for s in tail) - base.rss_anon_kib,
        "rss_slope_kib_per_turn": round(_slope([(s.turn, s.rss_anon_kib) for s in tail]), 4),
        "fds_range": [min(s.fds for s in tail), max(s.fds for s in tail)],
        "tasks_range": [min(s.tasks for s in tail), max(s.tasks for s in tail)],
        "threads_range": [min(s.threads for s in tail), max(s.threads for s in tail)],
    }


#: Threads come from bounded pools that start lazily (asyncio's default
#: executor resolves names, at most 32 threads; the runtime's blocking pool):
#: they may be started late in the run, never past the pools' size.
THREADS_CEILING = 96


def _check(verdict: dict[str, object]) -> None:
    assert verdict["rss_slope_kib_per_turn"] <= RSS_SLOPE_KIB, verdict
    for key in ("fds_range", "tasks_range"):
        low, high = verdict[key]  # type: ignore[misc]
        assert high - low <= 2, (key, verdict)
    assert verdict["threads_range"][1] <= THREADS_CEILING, verdict  # type: ignore[index]


async def test_thousands_of_turns_on_a_fake_server(provider_kind: str, record) -> None:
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
async def test_thousands_of_turns_against_the_model(provider_kind: str, live_url: str, record) -> None:
    # A live model is slower; a run shorter than the warm-up fits the slope
    # to its second half.
    turns = int(os.environ.get("PROTOCORE_SOAK_LIVE_TURNS", "2000"))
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
