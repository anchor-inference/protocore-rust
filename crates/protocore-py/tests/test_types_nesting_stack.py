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
    done = subprocess.run([sys.executable, "-P", str(PROBE), "--stack", str(depth), *more],
                          capture_output=True, text=True, timeout=600)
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
