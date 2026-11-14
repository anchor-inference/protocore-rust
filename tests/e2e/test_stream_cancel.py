# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A streamed answer, stopped in the middle, and the turn after it.

The deltas reach the reader as they are produced; a host stops the run from
another task, either with ``QueryEngine.stop()`` or by cancelling the task
that iterates it. Afterwards: the driving task has ended, no task the run
started is left behind, the connection that carried the stream is closed (a
fake server sees its client go away; against the model the process holds no
more connections than the pool keeps), and the provider serves the next turn.

What the engine does next is the upstream package's behaviour, measured on
it and asserted here for both: ``stop()`` cancels the driving task (it ends
with ``CancelledError``; the state stays ``running``), and the stop is
one-way - the next turn on that engine ends cancelled without a request, so
the host carries on with a new engine on the same provider. A cancelled task
leaves the engine as it was, and its next turn runs.
"""
from __future__ import annotations

import asyncio
import time

import pytest

from protocore.runtime.events import EventType
from protocore.runtime.loop_state import LoopState

from _fake_server import FakeOpenAIServer, Reply
from _harness import build_run, close_provider, live_tasks, make_provider, stop_reasons, user

DELTAS_BEFORE_STOP = 5


async def _stop_mid_stream(run, how: str, prompt: str, *, deadline: float = 60.0) -> dict[str, object]:
    seen: list[object] = []
    first_delta: list[float] = []
    started = time.perf_counter()
    enough = asyncio.Event()

    async def drive() -> None:
        async for evt in run.engine.run(user(prompt)):
            seen.append(evt)
            if evt.type is EventType.CONTENT_BLOCK_DELTA:
                if not first_delta:
                    first_delta.append(time.perf_counter() - started)
                if sum(1 for e in seen if e.type is EventType.CONTENT_BLOCK_DELTA) >= DELTAS_BEFORE_STOP:
                    enough.set()

    driver = asyncio.create_task(drive())
    await asyncio.wait_for(enough.wait(), deadline)
    stopped_at = time.perf_counter()
    if how == "stop":
        run.engine.stop()
    else:
        driver.cancel()
    outcome = "returned"
    try:
        await asyncio.wait_for(driver, 15.0)
    except asyncio.CancelledError:
        outcome = "cancelled"
    except Exception as exc:  # noqa: BLE001 - what the run ended with is the result
        outcome = f"raised {type(exc).__name__}"
    run.events.extend(seen)  # type: ignore[arg-type]
    return {
        "outcome": outcome,
        "stop_seconds": round(time.perf_counter() - stopped_at, 3),
        "first_delta_seconds": round(first_delta[0], 3) if first_delta else None,
        "deltas": sum(1 for e in seen if e.type is EventType.CONTENT_BLOCK_DELTA),  # type: ignore[attr-defined]
        "stops": stop_reasons(seen),  # type: ignore[arg-type]
        "state": run.engine.state.value,
    }


async def _next_turn(run, prompt: str) -> tuple[str, str]:
    """The next turn on the same engine, and one on a new engine of the provider."""
    if run.engine.is_terminal:
        run.engine.rearm()
    await run.turn(prompt)
    same = run.engine.state.value
    fresh = build_run(run.provider, run_id="run-e2e-after")
    await fresh.turn(prompt)
    return same, fresh.engine.state.value


@pytest.mark.parametrize("how", ["stop", "cancel"])
async def test_a_stream_stopped_in_the_middle_on_a_fake_server(provider_kind: str, how: str, record) -> None:
    with FakeOpenAIServer() as server:
        server.push(Reply(kind="slow_text", text="word", deltas=400, seconds=0.02))
        provider = make_provider(provider_kind, server.base_url)
        run = build_run(provider)
        tasks_before = live_tasks()
        try:
            result = await _stop_mid_stream(run, how, "tell me a long story")
            await asyncio.sleep(0.3)
            tasks_after_stop = live_tasks()
            aborted = server.aborted
            requests_at_stop = server.requests()
            after = await _next_turn(run, "and now a short answer")
        finally:
            await close_provider(provider)
        record(provider=provider_kind, how=how, **result, tasks_before=tasks_before,
               tasks_after_stop=tasks_after_stop, server_saw_abort=aborted, next_turn=after,
               requests_at_stop=requests_at_stop, requests=server.requests())
    assert result["stop_seconds"] < 5, result
    assert 0 < result["deltas"] < 400, result
    assert tasks_after_stop == tasks_before, (tasks_before, tasks_after_stop)
    assert aborted == 1, "the stream's connection was closed under the server"
    _assert_upstream_shape(how, result, after)
    # A stopped engine asks nothing more; the new engine asks once.
    assert server.requests() - requests_at_stop == (1 if how == "stop" else 2)


def _assert_upstream_shape(how: str, result: dict[str, object], after: tuple[str, str]) -> None:
    assert result["outcome"] == "cancelled", result
    assert result["state"] == LoopState.RUNNING.value, result
    assert result["stops"] == [], result
    same, fresh = after
    assert same == (LoopState.CANCELLED.value if how == "stop" else LoopState.COMPLETED.value), after
    assert fresh == LoopState.COMPLETED.value, after


@pytest.mark.live
@pytest.mark.parametrize("how", ["stop", "cancel"])
async def test_a_live_stream_stopped_in_the_middle(provider_kind: str, how: str, live_url: str, record) -> None:
    import psutil

    host_port = live_url.split("//", 1)[1].split("/", 1)[0]
    port = int(host_port.rsplit(":", 1)[1]) if ":" in host_port else 80

    def connections() -> int:
        return sum(1 for c in psutil.Process().net_connections(kind="tcp")
                   if c.raddr and c.raddr.port == port and c.status == psutil.CONN_ESTABLISHED)

    provider = make_provider(provider_kind, live_url)
    run = build_run(provider)
    tasks_before = live_tasks()
    try:
        result = await _stop_mid_stream(
            run, how, "Count from 1 to 400, one number per line, nothing else.", deadline=120.0
        )
        await asyncio.sleep(0.5)
        tasks_after_stop = live_tasks()
        held = connections()
        after = await _next_turn(run, "Reply with the single word: ready")
    finally:
        await close_provider(provider)
    record(provider=provider_kind, how=how, **result, tasks_before=tasks_before,
           tasks_after_stop=tasks_after_stop, connections_after_stop=held, next_turn=after)
    assert result["stop_seconds"] < 5, result
    assert tasks_after_stop == tasks_before, (tasks_before, tasks_after_stop)
    assert held <= 1, "only an idle pooled connection may stay open"
    _assert_upstream_shape(how, result, after)
