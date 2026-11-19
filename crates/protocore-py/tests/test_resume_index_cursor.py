# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A snapshot's indexes and cursors into a list, at the edges of the list, on the pin and on the wheel.

``tool_precondition_index``, ``compact_checkpoint.retained_from_index``,
``prompt_anchor.prefix_length``, ``provider_chain_advances`` and
``lanes[].cursor`` each point into a list the engine holds. For each, the
probe resumes a snapshot with ``-1``, ``-100``, ``-len``, ``-len-1``, ``0``,
``len - 1``, ``len``, ``len + 1`` and the top of the counters' range, and
records what the resume did and what the next steps that read the field did:
the turn, the admission of a tool result the caller brings, the module's own
functions, the request the provider got. Within the counters' range every row
is the pin's, the error class and its text included, raised at the same step
with the same state left behind; past it the resume is a ``ValueError`` naming
the field (``test_resume_counter_range.py``).
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_resume_index_cursor_probe.py")
LIMIT = 2**53 - 1
FIELDS = {
    "tool_precondition_index",
    "compact_checkpoint.retained_from_index",
    "CompactCheckpoint.from_dict",
    "prompt_anchor.prefix_length",
    "provider_chain_advances",
    "lanes.cursor",
}


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _answers(*args: str) -> tuple[list[dict], str]:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return [json.loads(line) for line in out.stdout.splitlines()], out.stderr


@pytest.fixture(scope="module")
def answers() -> tuple[list[dict], list[dict], str]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    pin, _ = _answers(str(tree))
    wheel, stderr = _answers()
    return pin, wheel, stderr


def _key(row: dict) -> tuple:
    return (row["field"], row["len"], row["value"], row.get("scenario"), row.get("walked"))


def _past(row: dict) -> bool:
    """A counter past the range a native engine restores (the checkpoint row is no resume)."""
    return row["value"] in ("2**53", "2**62") and row["field"] != "CompactCheckpoint.from_dict"


def test_the_probe_covers_every_index_field(answers) -> None:
    pin, wheel, _ = answers
    assert [_key(a) for a in pin] == [_key(a) for a in wheel]
    assert {a["field"] for a in pin} == FIELDS
    # Three list lengths for the preconditions, three scenarios each.
    assert sum(a["field"] == "tool_precondition_index" for a in pin) == 3 * 11 * 3
    # The edges of the list are among the values.
    assert {"-1", "-100", "-len", "-len-1", "len-1", "len", "len+1"} <= {a["value"] for a in pin}


def test_no_case_panics(answers) -> None:
    _, wheel, stderr = answers
    assert "panicked" not in stderr
    assert "PanicException" not in json.dumps(wheel)


def test_within_the_range_every_row_is_the_pins(answers) -> None:
    pin, wheel, _ = answers
    checked = 0
    for p, w in zip(pin, wheel):
        if _past(p):
            continue
        assert w == p, (p, w)
        checked += 1
    assert checked == 137


def test_a_precondition_index_before_the_start_fails_the_next_step_with_an_index_error(answers) -> None:
    pin, wheel, _ = answers
    rows = [
        (p, w)
        for p, w in zip(pin, wheel)
        if p["field"] == "tool_precondition_index" and p["scenario"] != "calls" and not _past(p)
    ]
    failing = [(p, w) for p, w in rows if str(p.get("turn", "")).startswith("IndexError")]
    # -1 with no entries, -100, -len-1 and len-1 with no entries: the index is before the tuple.
    assert len(failing) >= 12
    for p, w in failing:
        assert w["resume"] == "ok", w
        assert w["turn"] == "IndexError: tuple index out of range", w
        assert w == p, (p, w)
    # The same index within -len..-1 reads from the end of the entries and runs the turn.
    running = [
        (p, w) for p, w in rows
        if p["field"] == "tool_precondition_index" and p["value"] == "-len" and p["len"] > 0
    ]
    assert running
    for p, w in running:
        assert not str(w["turn"]).startswith("IndexError"), w


def test_the_modules_functions_raise_the_index_error_with_nothing_changed(answers) -> None:
    pin, wheel, _ = answers
    names = (
        "current_entry", "outstanding_tool", "is_exhausted", "failure_message",
        "charge_attempt", "observe_tool_result",
    )
    seen = 0
    for p, w in zip(pin, wheel):
        if p["field"] != "tool_precondition_index" or p["scenario"] != "calls" or _past(p):
            continue
        if p["current_entry"].startswith("IndexError"):
            for name in names:
                assert w[name] == "IndexError: tuple index out of range", (name, w)
            assert w["after"] == p["after"] and w["attempts"] == p["attempts"], (p, w)
            seen += 1
    assert seen >= 8


def test_past_the_range_the_resume_is_refused_naming_the_field(answers) -> None:
    pin, wheel, _ = answers
    refused = {}
    for p, w in zip(pin, wheel):
        if not _past(p) or w == p:
            continue
        # The pin resumes (or refuses a chain that cannot reach the rung); the wheel holds
        # a restored counter to the I-JSON range and says so, naming the field.
        assert w["resume"].startswith("ValueError: snapshot "), w
        assert "outside the range" in w["resume"], w
        assert "after" not in w, w
        refused[p["field"]] = refused.get(p["field"], 0) + 1
    # The counters with a name in `COUNTER_FIELDS`; the checkpoint's index is the pin's at any size.
    assert refused == {
        "tool_precondition_index": 3 * 3 * 2,
        "prompt_anchor.prefix_length": 2,
        "provider_chain_advances": 2 * 2,
        "lanes.cursor": 2,
    }
