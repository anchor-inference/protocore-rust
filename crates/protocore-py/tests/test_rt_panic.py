# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A panic in native code ends the turn it happened in, and nothing else.

A panic never crosses into the interpreter as an unwind: the turn's future is
run under ``catch_unwind``, so the consumer gets ``PanicException`` and the
loop, the runtime's workers and the process carry on. ``PanicException`` is a
``RuntimeError`` (a host's ``except Exception`` catches it) whose message
says where the panic happened, at every entry point of the extension. These
tests panic on
both ways a turn is polled (the consumer's step, the runtime alone), inside
the work a turn left running, inside a branch of a gather, while a native
lock is held, and in a turn many at once, and then run ordinary turns on the
same loop and the same workers.
"""
from __future__ import annotations

import asyncio
import subprocess
import sys
import textwrap
import time

import pytest

from conftest import collect


def _is_panic(caught: pytest.ExceptionInfo[BaseException]) -> bool:
    return type(caught.value).__name__ == "PanicException" and isinstance(caught.value, RuntimeError)


def _says_where(error: BaseException, message: str) -> bool:
    text = str(error)
    return text.startswith(message + " (panicked at ") and ".rs:" in text


async def _until(predicate, timeout: float = 5.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        await asyncio.sleep(0.01)
    return predicate()


async def test_a_panic_ends_its_turn_and_the_next_turn_runs(scripted):
    with pytest.raises(BaseException, match="boom") as caught:
        await collect(scripted([("emit", 1), ("panic", "boom")]))
    assert _is_panic(caught)
    assert await collect(scripted([("emit_range", 3)])) == [0, 1, 2]


async def test_a_panic_after_a_host_call_releases_what_the_turn_held(scripted, new_state):
    state = new_state()
    seen = []

    async def tool():
        seen.append("tool")
        return 1

    with pytest.raises(BaseException, match="after the call") as caught:
        await collect(scripted([("state_push", 1), ("host", 0, (), True), ("panic", "after the call")], hosts=[tool], state=state))
    assert _is_panic(caught)
    assert seen == ["tool"]
    # The state's lock was released by the unwind: the next turn takes it.
    assert await collect(scripted([("state_push", 2), ("emit", "ok")], state=state)) == ["ok"]


async def test_a_panic_in_a_branch_of_a_gather_fails_the_turn_alone(scripted):
    async def slow():
        await asyncio.sleep(0.01)
        return "slow"

    turn = scripted([("fail_fast", [[("panic", "branch")], [("host", 0, (), True)]])], hosts=[slow])
    with pytest.raises(BaseException, match="branch") as caught:
        await collect(turn)
    assert _is_panic(caught)
    assert await collect(scripted([("emit", "after")])) == ["after"]


async def test_a_panic_in_work_left_running_ends_that_work_alone(scripted):
    turn = scripted([("detach", [("loop_sleep", 0.02), ("panic", "left")]), ("emit", 1)])
    assert await collect(turn) == [1]
    assert turn.outcomes == ["ok"]
    # The work panics after the turn ended; the loop and the runtime go on.
    await asyncio.sleep(0.1)
    assert await collect(scripted([("emit", "still")])) == ["still"]


async def test_turns_that_panic_at_once_leave_every_worker_serving(scripted):
    async def one(i):
        steps = [("sleep", 0.001), ("panic", f"p{i}")] if i % 2 else [("sleep", 0.001), ("emit", i)]
        try:
            return await collect(scripted(steps))
        except BaseException as exc:  # noqa: BLE001 - the panic is the point
            return type(exc).__name__

    results = await asyncio.gather(*(one(i) for i in range(64)))
    assert results == [("PanicException" if i % 2 else [i]) for i in range(64)]
    # Every worker of the runtime still polls turns.
    after = await asyncio.gather(*(collect(scripted([("sleep", 0.001), ("emit", i)])) for i in range(64)))
    assert after == [[i] for i in range(64)]


@pytest.mark.turn_paths("consumer")
def test_a_panic_does_not_take_the_process_down():
    """In a fresh interpreter, on both paths, with the loop run to its end."""
    script = textwrap.dedent(
        """
        import asyncio
        from protocore._rs import native
        from protocore.native import run_generator

        async def collect(turn):
            return [e async for e in run_generator(None, turn)]

        async def main():
            for limit in (0, 2**62):
                native._inline_max_history(limit)
                try:
                    await collect(native._TestTurn([("panic", "down")], [], [], None))
                except BaseException as exc:
                    assert type(exc).__name__ == "PanicException", exc
                assert await collect(native._TestTurn([("emit", "up")], [], [], None)) == ["up"]
            print("survived")

        asyncio.run(main())
        """
    )
    proc = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=120)
    assert proc.returncode == 0, proc.stderr
    assert proc.stdout.strip().endswith("survived")


async def test_a_panic_of_a_turn_is_caught_by_except_exception_and_says_where(scripted):
    try:
        await collect(scripted([("emit", 1), ("panic", "caught")]))
    except Exception as exc:  # noqa: BLE001 - what a host's guard does
        caught = exc
    else:
        pytest.fail("the turn did not raise")
    assert type(caught).__name__ == "PanicException"
    assert isinstance(caught, RuntimeError)
    assert _says_where(caught, "caught"), str(caught)


@pytest.mark.turn_paths("consumer")
def test_a_panic_at_any_entry_point_is_a_runtime_error_that_says_where():
    from protocore._rs import native

    state = native._TestState()
    entries = [
        (lambda: state.panic("a method panicked"), "a method panicked"),
        (lambda: state.panicking, "a getter panicked"),
        (lambda: state[7], "a slot panicked at 7"),
        (lambda: native._panic("a function panicked"), "a function panicked"),
    ]
    for call, message in entries:
        try:
            call()
        except Exception as exc:  # noqa: BLE001 - what a host's guard does
            assert type(exc).__name__ == "PanicException", exc
            assert isinstance(exc, RuntimeError)
            assert _says_where(exc, message), str(exc)
        else:
            pytest.fail(f"{message!r} did not raise")
