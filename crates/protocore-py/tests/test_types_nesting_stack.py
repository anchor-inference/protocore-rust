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


#: The operations that write a value the model holds: ``ToolCall.arguments`` is the caller's own object, and those are
#: written by ``pydantic_core``'s serializer, which recurses on the stack by itself: 170 levels of it end a thread of 256 KiB (169 on 3.14)
#: (the pin's model with the same ``pydantic_core``, at the same depth: it is that library's, which the wheel calls on a heap
#: segment of its own, so that its levels are not counted against the thread's stack).
HELD_WRITES = ("dump", "dump_json_mode", "dump_json")
HELD_OPERATIONS = ("ctor", "validate", "validate_json", "copy", "copy_deep", "deepcopy", "eq")


@pytest.mark.parametrize("depth", [254, 255])
def test_a_document_as_deep_as_a_model_holds_does_not_take_a_thread_of_256_kib_down(depth: int) -> None:
    """The deepest value the wheel accepts, in a thread with a stack of 256 KiB, through every way of using a model:
    ``model_validate``, ``model_validate_json``, ``model_dump``, ``model_dump_json``, ``model_copy``, a snapshot of
    an engine and its resume. Only the wheel is asked: the pin's own dump of 199 levels ends a thread of this size.
    The walks over the value are bounded by the document's depth; this is what that bound costs the stack."""
    found = run(depth, "--thread-stack-kb", "256", "--without", "ToolCall.arguments")
    assert len(found) > 100
    loud(found)
    # What the document holds, it holds whole, and writes: at 254 the fields that take 255 containers answer every operation but
    # the reading of JSON text (the reference's reader gives up past 200 levels); at 255 the field refuses it by name, as it does
    # at any depth past what it holds, and the process lives.
    for field in ("ToolResult.metadata", "Session.metadata"):
        for kind in ("d", "l"):
            for op in ("ctor", "validate", "dump", "dump_json_mode", "dump_json", "copy", "copy_deep", "deepcopy", "eq", "roundtrip_dict"):
                answer = found.get(f"{field} {kind} {depth} {op}")
                if depth == 254:
                    assert answer == "ok", (field, kind, op, answer)
                else:
                    assert answer is None or answer.startswith("ValidationError"), (field, kind, op, answer)
            for op in ("validate_json", "validate_json_bytes"):
                assert found[f"{field} {kind} {depth} {op}"].startswith("ValidationError: 1x json_invalid"), (field, kind, op)
    # The snapshot is resumed, written again and resumed from what was written (a tool call's arguments are a text here).
    key = f"snapshot history arguments_json {depth}"
    assert found[key]["ok"] and found[key]["written"] == "ok" and found[key]["again"] == "ok", (key, found[key])


@pytest.mark.parametrize("op", HELD_OPERATIONS)
@pytest.mark.parametrize("kind", ["d", "l"])
@pytest.mark.parametrize("depth", [254, 255])
def test_the_field_that_holds_the_callers_object_at_that_depth_does_not_take_a_small_thread_down(depth: int, kind: str, op: str) -> None:
    """``ToolCall.arguments`` takes any depth and holds the caller's own object: read, copied and compared in a thread of 256 KiB
    it answers."""
    done = run_one("ToolCall.arguments", kind, str(depth), op, kilobytes=256)
    assert done.returncode == 0, f"the process ended with {done.returncode}: {done.stderr[-1500:]}"
    answer = done.stdout.strip()
    assert answer == "ok" or answer.startswith(LOUD), answer


#: The stacks a thread is given for a depth, as multiples of the one asked: the serializer of ``pydantic_core`` takes a stack that
#: depends on the interpreter and on the library's version (on 3.15 with ``pydantic_core`` 2.50 the pin's own ``model_dump_json``
#: of 150 levels ends a thread of 256 KiB and of 384 KiB, where on 3.12 to 3.14 it lives in 256 KiB).
STACKS = (1, 2, 4, 8, 16)


@pytest.mark.parametrize("op", HELD_WRITES)
@pytest.mark.parametrize("depth, kilobytes", [(150, 256), (255, 384)])
def test_the_held_object_is_written_where_the_pins_serializer_writes_it(op: str, depth: int, kilobytes: int) -> None:
    """The caller's object in ``ToolCall.arguments`` is written by ``pydantic_core``'s serializer, which recurses on the stack by
    itself: a thread of 256 KiB lives to 169 levels (168 on 3.14, 148 on 3.15) and ends at the next, the pin's model as this one
    (measured; the pin's own ``model_dump_json`` on 3.15 ends it from about 91). The pin is asked first, on the stacks of ``STACKS``
    in turn, and the wheel on the first that lets the pin live: it lives there too and writes what the pin writes. A stack on which
    the pin ends the process is no comparison, so none is made there."""
    case = ("ToolCall.arguments", "d", str(depth), op)
    ended = []
    for factor in STACKS:
        size = kilobytes * factor
        pin = run_one(*case, kilobytes=size, python=reference_python(), tree=str(pinned_tree()))
        if pin.returncode == 0:
            break
        ended.append((size, pin.returncode))
    else:
        pytest.fail(f"the pin's process ended on every stack tried: {ended}")
    wheel = run_one(*case, kilobytes=size)
    assert wheel.returncode == 0, f"the process ended with {wheel.returncode} on {size} KiB, where the pin lives: {wheel.stderr[-1500:]}"
    assert wheel.stdout == pin.stdout


@pytest.mark.skipif(sys.platform == "win32", reason="pydantic-core guards the depth of a serialization with a "
                    "lower limit on Windows, for the pin's models too")
@pytest.mark.parametrize("op", HELD_WRITES)
@pytest.mark.parametrize("kind", ["d", "l"])
@pytest.mark.parametrize("depth", [150, 200, 255])
def test_the_held_object_is_written_to_the_depth_a_model_holds_in_a_thread_of_256_kib(depth: int, kind: str, op: str) -> None:
    """The serializer of ``pydantic_core`` is called on a segment of the heap, so the levels it writes are not taken from the thread's
    stack: the pin's own dump ends a thread of 256 KiB from 170 levels (the test above compares them where the pin lives), and the
    wheel's does not, in a release build and in a debug one, whose frames in front of the call are several times the size."""
    done = run_one("ToolCall.arguments", kind, str(depth), op, kilobytes=256)
    assert done.returncode == 0, f"the process ended with {done.returncode}: {done.stderr[-1500:]}"
    assert done.stdout.strip() == "ok", done.stdout


#: A walk over a document runs where it finds itself when the thread has ``RED_ZONE`` of stack left (1.5 MiB in a debug build, 768 KiB in a
#: release one) and on a segment of the heap below that, so a walk that needs more than the room it keeps ends the thread on a stack just
#: over it. A debug build of the whole of the deepest document a model holds takes about 830 KiB (3 KiB a level; a release build 320 to
#: 384 KiB), which 512 KiB, the room kept once, did not leave in a debug build: a thread
#: of 640 to 768 KiB was ended by a read of ``ToolCall.arguments`` and by the conversion of a dump (``SIGSEGV``, or the interpreter's
#: own fatal error for a stack of 621 kB used), and one of 160 KiB by the writer of a JSON document that had no guard at all.
STACK_SIZES = (160, 640, 768, 896, 1024, 1536, 1664)


@pytest.mark.parametrize("kilobytes", STACK_SIZES)
@pytest.mark.parametrize("depth", [254, 255])
def test_a_document_as_deep_as_a_model_holds_is_walked_on_a_thread_of_any_size(depth: int, kilobytes: int) -> None:
    """Every way of using a model of the whole probe (``ToolCall.arguments`` and the snapshots too), on threads whose stack is the
    room a walk keeps and just over it as well as under it."""
    found = run(depth, "--thread-stack-kb", str(kilobytes))
    assert len(found) > 100
    loud(found)
