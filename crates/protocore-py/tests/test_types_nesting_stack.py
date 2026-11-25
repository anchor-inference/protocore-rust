# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A value nested 10 000 or 100 000 containers deep is refused loudly, and never takes the process down.

Every way of using a model (``test_types_nesting_limits_probe.py``, its ``--stack`` form) is asked of a value
far past every limit on the way, in the main thread and in a thread with a stack of 2 MiB (what a thread pool's worker has; the pin's
own reader gives up below that on 3.12). A native
walk that recursed without a bound would overflow the stack and end the process: the child's exit status says so.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from pin_compare import answers as ask_pin
from pin_compare import pinned_tree, reference_python

PROBE = Path(__file__).with_name("test_types_nesting_limits_probe.py")
#: What a refusal of a value too deep to read, hold or write is: a named error, never a crash.
LOUD = ("ValidationError", "ValueError", "RecursionError", "PydanticSerializationError")


def run(depth: int, *more: str) -> dict:
    done = subprocess.run([sys.executable, "-P", str(PROBE), "--stack", str(depth), *more], capture_output=True, text=True,
                          timeout=600, env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert done.returncode == 0, f"the process ended with {done.returncode}: {done.stderr[-2000:]}"
    return json.loads(done.stdout)


def loud(found: dict) -> None:
    odd = {k: v for k, v in found.items() if isinstance(v, str) and v != "ok" and not v.startswith(LOUD)}
    assert not odd, json.dumps(dict(list(odd.items())[:5]), indent=1)
    odd = {k: v for k, v in found.items() if isinstance(v, dict) and not (v.get("ok") or str(v).startswith(LOUD))}
    assert not odd, json.dumps(dict(list(odd.items())[:5]), indent=1)


@pytest.mark.parametrize("depth", [10_000, 100_000])
def test_a_value_nested_far_past_every_limit_is_refused_and_the_process_lives(depth: int) -> None:
    found = run(depth)
    assert len(found) > 100
    loud(found)
    # What the reference refuses by name it is refused by name here, whatever the depth.
    for name in ("Message.metadata", "ToolResultBlock.metadata", "ToolResult.ui_payload", "Event.payload"):
        for kind in ("d", "l"):
            assert f"{name} is nested deeper than 200 levels" in found[f"{name} {kind} {depth} ctor"], name
    # A text the reference's reader refuses is its ``json_invalid`` for every model.
    for key, answer in found.items():
        # (``arguments_json`` holds the nesting in a string, which is no nesting of the document.)
        if key.endswith(("validate_json", "validate_json_bytes")) and "arguments_json" not in key:
            assert answer.startswith("ValidationError: 1x json_invalid Invalid JSON: recursion limit exceeded"), key


@pytest.mark.parametrize("depth", [10_000])
def test_the_deep_value_is_refused_as_the_pin_refuses_it(depth: int) -> None:
    pin = ask_pin(reference_python(), PROBE, str(pinned_tree()), "--stack", str(depth))
    wheel = run(depth)
    for key in pin:
        op = key.rsplit(" ", 1)[-1]
        # Where the reference holds a value its validators leave alone, the wheel refuses it (``HELD_TO``);
        # where either refuses it by reading it as text or by validating the field, they say the same.
        if op in ("validate_json", "validate_json_bytes") or key.startswith(("Message.metadata", "ToolResultBlock.metadata",
                                                                           "ToolResult.ui_payload", "Event.payload")):
            if key in wheel:
                assert pin[key] == wheel[key], (key, pin[key], wheel[key])


def test_the_same_in_a_thread_with_a_small_stack() -> None:
    found = run(10_000, "--thread-stack-kb", "2048")
    assert len(found) > 100
    loud(found)


def run_one(*case: str, kilobytes: int, python: str = sys.executable, tree: str | None = None) -> subprocess.CompletedProcess:
    argv = [python, "-P", str(PROBE)] if tree is None else [python, "-P", str(PROBE), tree]
    # No bytecode is written: ``tree`` is the pinned checkout, which nothing of a test may change.
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    return subprocess.run([*argv, "--one", *case, "--thread-stack-kb", str(kilobytes)], capture_output=True, text=True,
                          timeout=600, env=env)


#: The stack of the thread for a depth: the interpreter frees a list nested ``n`` deep with ``n`` frames of its own
#: (``list_dealloc``, about 50 bytes each on 3.13, whose trashcan is bounded by a count of 10 000 levels), the
#: probe's own value included, so a list of 10 000 needs more than 256 KiB with the pin as with the wheel.
STACK_OF = {1000: 256, 3000: 256, 10_000: 1024}


@pytest.mark.parametrize("depth", sorted(STACK_OF))
@pytest.mark.parametrize("op", ["ctor", "validate", "validate_json"])
@pytest.mark.parametrize("name", ["ToolResult.metadata", "Message.reasoning_items", "Message.metadata"])
def test_a_small_thread_is_not_taken_down_by_a_deep_list(name: str, op: str, depth: int) -> None:
    """A refusal that is worded as the reference words it was made by a Python function that walked the value
    (``refusal._plain``) once per level through a generator, which the interpreter runs with a frame on the
    thread's stack for each: a list nested 1 000 deep ended a thread of 256 KiB (``SIGSEGV``) on 3.13. It is a
    list now, and the interpreter's own limit raises ``RecursionError`` before the stack is spent."""
    done = run_one(name, "l", str(depth), op, kilobytes=STACK_OF[depth])
    assert done.returncode == 0, f"the process ended with {done.returncode}: {done.stderr[-1500:]}"
    answer = done.stdout.strip()
    assert answer == "ok" or answer.startswith(LOUD), answer


def test_the_repr_of_a_list_nested_10_000_deep_is_the_interpreters_and_the_pins() -> None:
    """``repr()`` of a model that holds a list nested 10 000 deep is the interpreter's own ``list_repr`` over the held
    list, on the caller's stack: on 3.13, whose limit on C recursion is a count, not the stack, a thread of 2 MiB cannot
    take it (the process ends), with the pin's model as with this one. The probe's ``repr`` is asked here, alone,
    and nowhere else; where the interpreter raises ``RecursionError``, so do both."""
    case = ("ToolCall.arguments", "l", "10000", "repr")
    wheel = run_one(*case, kilobytes=2048)
    pin = run_one(*case, kilobytes=2048, python=reference_python(), tree=str(pinned_tree()))
    assert wheel.returncode == pin.returncode, (wheel.returncode, pin.returncode)
    if wheel.returncode == 0:
        assert wheel.stdout == pin.stdout
