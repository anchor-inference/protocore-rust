# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The policies area's pure functions on the wheel, against the pin's own.

The pin's ``deadline_clock`` and ``loop_guard`` are loaded straight from the
pinned checkout under a private name (they import only the standard library
and ``LoopConstants``) and asked what the extension's module is asked.
``PROTOCORE_PINNED_TREE`` names the checkout (the gate sets it); without it
the checkout of ``export/UPSTREAM``'s commit under ``export/pinned/`` is used.
"""
from __future__ import annotations

import importlib.util
import math
import os
import sys
from pathlib import Path

import pytest

import protocore.runtime.deadline_clock as native_clock
import protocore.runtime.loop_guard as native_guard
from protocore.contracts.runtime_constants import LoopConstants


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _load(relative: str):
    source = _pinned_tree() / "protocore" / relative
    assert source.is_file(), f"the pin's {relative} is not at {source}; set PROTOCORE_PINNED_TREE"
    name = "_pinned_" + relative.replace("/", "_").removesuffix(".py")
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


pin_clock = _load("runtime/deadline_clock.py")
pin_guard = _load("runtime/loop_guard.py")


def same(native, pinned):
    """The same outcome: a value, or an exception of the same name and text."""
    try:
        want = pinned()
    except Exception as exc:  # noqa: BLE001 - the outcome is what is compared
        with pytest.raises(Exception) as got:  # noqa: B017 - the class is compared by name
            native()
        assert (type(got.value).__name__, str(got.value)) == (type(exc).__name__, str(exc))
        return
    got = native()
    assert type(got).__name__ == type(want).__name__
    assert got == want or (isinstance(want, float) and math.isnan(want) and math.isnan(got))


# ---- deadline_clock ----------------------------------------------------

VALUES = [0, 1, 7, -1, 0.0, 5.5, -0.5, float("nan"), float("inf"), float("-inf"), True, False, None, "5", [1],
          10**30, 2**70]


@pytest.mark.parametrize("value", VALUES, ids=repr)
def test_parse_deadline_seconds_answers_as_the_pin(value):
    same(
        lambda: native_clock.parse_deadline_seconds(value, field_name="f"),
        lambda: pin_clock.parse_deadline_seconds(value, field_name="f"),
    )


def test_the_refusal_is_the_facades_invalid_deadline_snapshot():
    with pytest.raises(native_clock.InvalidDeadlineSnapshot, match="f must be a finite nonnegative number"):
        native_clock.parse_deadline_seconds(True, field_name="f")


@pytest.mark.parametrize("started,now", [(0.0, 99.0), (10.0, 4.0), (10.0, 14.5), (10.0, 10.0), (0.5, 0.25)])
def test_consumed_deadline_seconds_answers_as_the_pin(started, now):
    same(
        lambda: native_clock.consumed_deadline_seconds(started_monotonic=started, now_monotonic=now),
        lambda: pin_clock.consumed_deadline_seconds(started_monotonic=started, now_monotonic=now),
    )


@pytest.mark.parametrize("epoch", [0.0, 900.0, 1000.0, 2000.0, float("nan"), -3.0, None, False, 12])
@pytest.mark.parametrize("elapsed", [0.0, 30.0, 100.0, float("inf"), True])
@pytest.mark.parametrize("wall,mono", [(1000.0, 50.0), (500.0, 0.0)])
def test_restore_deadline_clock_answers_as_the_pin(epoch, elapsed, wall, mono):
    def ask(module):
        return lambda: module.restore_deadline_clock(
            persisted_epoch=epoch, persisted_elapsed=elapsed, now_wall=wall, now_monotonic=mono)

    try:
        want = ask(pin_clock)()
    except Exception as exc:  # noqa: BLE001
        with pytest.raises(Exception) as got:  # noqa: B017 - the class is compared by name
            ask(native_clock)()
        assert (type(got.value).__name__, str(got.value)) == (type(exc).__name__, str(exc))
        return
    got = ask(native_clock)()
    assert (got.epoch, got.monotonic_anchor, got.elapsed_seconds) == (
        want.epoch, want.monotonic_anchor, want.elapsed_seconds)


def test_restore_deadline_clock_defaults_are_the_unstamped_sentinel():
    got = native_clock.restore_deadline_clock(now_wall=5.0, now_monotonic=9.0)
    want = pin_clock.restore_deadline_clock(now_wall=5.0, now_monotonic=9.0)
    assert (got.epoch, got.monotonic_anchor, got.elapsed_seconds) == (
        want.epoch, want.monotonic_anchor, want.elapsed_seconds)


# ---- loop_guard --------------------------------------------------------

BUFFERS = [
    "", "a b a b", "x" * 40, "the quick brown fox jumps the quick brown fox jumps the quick brown fox jumps",
    "go\n\tgo   go   go", "aa\u00a0bb\u2003aa\u00a0bb", "think " * 9, "w1 w2 w3 w4 w1 w2 w3 w4",
    "\u044f\u0437\u044b\u043a \u043f\u043b\u0430\u043d \u044f\u0437\u044b\u043a \u043f\u043b\u0430\u043d \u044f\u0437\u044b\u043a",
    "same " * 12,
]


@pytest.mark.parametrize("buffer", BUFFERS, ids=lambda b: repr(b)[:24])
@pytest.mark.parametrize("min_chars,window", [(24, 32), (2, 4), (1, 2), (0, 0), (5, -1)])
def test_repeating_tail_cut_answers_as_the_pin(buffer, min_chars, window):
    same(
        lambda: native_guard.repeating_tail_cut(buffer, min_chars=min_chars, window_tokens=window),
        lambda: pin_guard.repeating_tail_cut(buffer, min_chars=min_chars, window_tokens=window),
    )


@pytest.mark.parametrize("enabled", [False, True])
@pytest.mark.parametrize("text", BUFFERS[:6], ids=lambda b: repr(b)[:24])
@pytest.mark.parametrize("reasoning", ["", "plain", BUFFERS[3]], ids=lambda b: repr(b)[:24])
def test_inspect_stream_repeat_answers_as_the_pin(enabled, text, reasoning):
    rc = LoopConstants(loop_guard_enabled=enabled)
    got = native_guard.inspect_stream_repeat(text, reasoning, rc)
    want = pin_guard.inspect_stream_repeat(text, reasoning, rc)
    assert got[:2] == want[:2]
    if want[2] is None:
        assert got[2] is None
    else:
        assert type(got[2]).__name__ == "LoopGuardHit"
        assert (got[2].kind, got[2].nudge_index, got[2].stripped_chars, got[2].fingerprint) == (
            want[2].kind, want[2].nudge_index, want[2].stripped_chars, want[2].fingerprint)


def test_the_hit_is_a_frozen_dataclass_of_the_facade():
    rc = LoopConstants(loop_guard_enabled=True)
    hit = native_guard.inspect_stream_repeat(BUFFERS[3], "", rc)[2]
    assert isinstance(hit, native_guard.LoopGuardHit)
    with pytest.raises(Exception):  # noqa: B017 - FrozenInstanceError or AttributeError
        hit.kind = "x"


ARGUMENTS = [
    '{"b": 1, "a": [1, 2]}', '{"z": "\u00e9", "a": null}', "ls -la", "", '"abc"', "[1,  2]", "5", "null",
    "1.50", '{"a": NaN}', '{bad json', {"b": 1, "a": 2}, {"k": {"y": 1, "x": [3, {"b": 0, "a": 0}]}},
    [1, {"b": 2, "a": 1}], 7, None, True, 2.5, {"u": "\u044f"}, {}, {1: "a", None: "b"}, {"n": 10**30},
    (1, 2), {"a": float("nan")},
]


@pytest.mark.parametrize("arguments", ARGUMENTS, ids=lambda a: repr(a)[:30])
def test_canonical_tool_fingerprint_answers_as_the_pin(arguments):
    same(
        lambda: native_guard.canonical_tool_fingerprint("Read", arguments),
        lambda: pin_guard.canonical_tool_fingerprint("Read", arguments),
    )


def test_a_non_json_argument_is_the_encoders_type_error():
    with pytest.raises(TypeError, match="not JSON serializable"):
        native_guard.canonical_tool_fingerprint("Read", {"a": object()})


@pytest.mark.parametrize("enabled", [False, True])
@pytest.mark.parametrize("limit", [1, 3])
@pytest.mark.parametrize("seen", [0, 1, 2, 3, 5])
def test_identical_tool_should_block_answers_as_the_pin(enabled, limit, seen):
    rc = LoopConstants(loop_guard_enabled=enabled, loop_guard_identical_tool_limit=limit)
    counts = {"t:{}": seen}
    assert native_guard.identical_tool_should_block("t:{}", counts, rc) == pin_guard.identical_tool_should_block(
        "t:{}", counts, rc)
    assert native_guard.identical_tool_should_block("other", counts, rc) == pin_guard.identical_tool_should_block(
        "other", counts, rc)


@pytest.mark.parametrize("text", ["", "a  b", " a\tb\n", "\u00a0x\u2003y", "one"])
def test_normalize_passage_answers_as_the_pin(text):
    assert native_guard._normalize_passage(text) == pin_guard._normalize_passage(text)
