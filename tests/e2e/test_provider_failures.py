# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a turn does when the endpoint fails, against a fake server on a socket.

Each case scripts the first replies of the server - an HTTP error, a 429 with
``Retry-After``, a connection closed before the status line or in the middle
of the stream, silence before the first byte, a stream with a line that is
not JSON, an empty body - and then lets it answer normally. The outcome a host
can see (how the turn ended, the state, the stop reasons, the error events,
how many requests went out, the answer) is compared with ``EXPECTED``, which
was measured on the upstream package's own provider: the wheel's two
providers must end every case the way the upstream one does.
"""
from __future__ import annotations

import time
from typing import Any

import pytest

from protocore.contracts.types import MessageRole
from protocore.runtime.events import EventType

from _fake_server import FakeOpenAIServer, Reply
from _harness import build_run, close_provider, live_rc, make_provider, stop_reasons, texts

FAIL_500 = Reply(kind="status", status=500)
CASES: dict[str, tuple[list[Reply], dict[str, Any]]] = {
    "500_once": ([FAIL_500], {}),
    "500_always": ([FAIL_500] * 12, {}),
    "503_once": ([Reply(kind="status", status=503)], {}),
    "429_retry_after": ([Reply(kind="status", status=429, headers={"retry-after": "1"})], {}),
    "400_refused": ([Reply(kind="status", status=400, body='{"error": {"message": "bad request"}}')], {}),
    "401_auth": ([Reply(kind="status", status=401)], {}),
    "drop_before_once": ([Reply(kind="drop_before")], {}),
    "drop_mid_once": ([Reply(kind="drop_mid", text="half", deltas=6)], {}),
    "first_byte_silence_once": (
        [Reply(kind="silence", seconds=2.0)],
        {"first_byte_timeout_seconds": 0.5, "first_byte_retries": 1},
    ),
    "first_byte_silence_always": (
        [Reply(kind="silence", seconds=3.0)] * 12,
        {"first_byte_timeout_seconds": 0.5, "first_byte_retries": 1},
    ),
    "broken_sse": ([Reply(kind="broken_sse")], {}),
    "empty_body": ([Reply(kind="empty")], {}),
    "empty_stream": ([Reply(kind="empty_stream")], {}),
}

#: Measured on the upstream package (``OpenAICompatibleProvider``), 2.0.0a26.
EXPECTED: dict[str, dict[str, Any]] = {
    '400_refused': {'outcome': 'returned', 'state': 'failed', 'stops': ['error'], 'errors': ['llm_provider_error'], 'requests': 1, 'answer': None},
    '401_auth': {'outcome': 'returned', 'state': 'failed', 'stops': ['error'], 'errors': ['llm_provider_error'], 'requests': 1, 'answer': None},
    '429_retry_after': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 2, 'answer': 'answer 1 to: say hello'},
    '500_always': {'outcome': 'returned', 'state': 'failed', 'stops': ['error'], 'errors': ['llm_provider_error'], 'requests': 3, 'answer': None},
    '500_once': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 2, 'answer': 'answer 1 to: say hello'},
    '503_once': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 2, 'answer': 'answer 1 to: say hello'},
    'broken_sse': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 1, 'answer': 'partial'},
    'drop_before_once': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 2, 'answer': 'answer 1 to: say hello'},
    'drop_mid_once': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 2, 'answer': 'answer 1 to: say hello'},
    'empty_body': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 2, 'answer': 'answer 1 to: say hello'},
    'empty_stream': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 2, 'answer': 'answer 1 to: Please continue.'},
    'first_byte_silence_always': {'outcome': 'returned', 'state': 'failed', 'stops': ['error'], 'errors': ['llm_timeout'], 'requests': 6, 'answer': None},
    'first_byte_silence_once': {'outcome': 'returned', 'state': 'completed', 'stops': ['end_turn'], 'errors': [], 'requests': 2, 'answer': 'answer 1 to: say hello'},
}


def _rc() -> Any:
    return live_rc(llm_transient_error_retry_backoff_base_seconds=0.0)


async def _drive(provider_kind: str, case: str) -> dict[str, Any]:
    replies, spec = CASES[case]
    with FakeOpenAIServer() as server:
        server.push(*replies)
        provider = make_provider(provider_kind, server.base_url, **spec)
        run = build_run(provider, rc=_rc())
        started = time.perf_counter()
        outcome = "returned"
        try:
            await run.turn("say hello")
        except Exception as exc:  # noqa: BLE001 - how the turn ended is the result
            outcome = f"raised {type(exc).__name__}"
        finally:
            await close_provider(provider)
        seconds = time.perf_counter() - started
        answers = texts(run.history(), MessageRole.assistant)
        errors = [evt.payload for evt in run.events if evt.type is EventType.ERROR]
        return {
            "outcome": outcome,
            "state": run.engine.state.value,
            "stops": stop_reasons(run.events),
            "errors": sorted({str(p.get("kind") or p.get("error_kind") or p.get("code") or "") for p in errors}),
            "requests": server.requests(),
            "answer": answers[-1] if answers else None,
            "seconds": round(seconds, 2),
        }


@pytest.mark.parametrize("case", sorted(CASES))
async def test_a_failing_endpoint_ends_the_turn_as_upstream(provider_kind: str, case: str, record) -> None:
    seen = await _drive(provider_kind, case)
    record(provider=provider_kind, case=case, **seen)
    if case == "429_retry_after" and seen["requests"] > 1:
        assert seen["seconds"] >= 0.9, "the retry waited for Retry-After"
    expected = EXPECTED.get(case)
    if expected is None:
        pytest.skip(f"no upstream measurement for {case}: {seen}")
    assert {k: seen[k] for k in expected} == expected
