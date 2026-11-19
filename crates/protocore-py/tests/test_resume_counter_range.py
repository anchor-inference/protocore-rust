# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A snapshot's counters at the edges of ``int64``, on the pin and on the wheel.

The reference counts in Python integers: every value resumes and every next
step counts on it. The wheel counts in ``i64`` and holds a restored counter
to the I-JSON range ``±(2**53 - 1)``: within it, every case answers as the
pin's (the resume, the next ledger entry, the turn, the values snapshotted
after each); past it the resume is a ``ValueError`` naming the field, and
nothing changed. No case ends in a panic.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_resume_counter_range_probe.py")
LIMIT = 2**53 - 1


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


def _value(label: str) -> int:
    return eval(label, {})  # noqa: S307 - the probe's own literals


# Differences that are not the counters' range: a heartbeat the native engine does not
# hold is refused loudly unless it is a fresh engine's 0, and a negative precondition
# index, which the pin's next turn fails on with IndexError and the wheel's does not.
KNOWN = {
    ("last_heartbeat_ms", "UnbuiltError"),
}
NEGATIVE_INDEX = "tool_precondition_index"


def test_the_probe_covers_every_counter(answers) -> None:
    pin, wheel, _ = answers
    assert [(a["field"], a["value"]) for a in pin] == [(a["field"], a["value"]) for a in wheel]
    assert len({a["field"] for a in pin}) >= 38


def test_no_case_panics(answers) -> None:
    _, wheel, stderr = answers
    assert "panicked" not in stderr
    for answer in wheel:
        assert "PanicException" not in answer.values(), answer
        assert "RuntimeError" not in answer.values(), answer


def test_within_the_range_every_case_answers_as_the_pin(answers) -> None:
    pin, wheel, _ = answers
    for p, w in zip(pin, wheel):
        if abs(_value(p["value"])) > LIMIT:
            continue
        if (w["field"], w.get("resume")) in KNOWN and p["value"] != "0":
            continue
        if p["field"] == NEGATIVE_INDEX and _value(p["value"]) < 0:
            continue
        assert w == p, (p, w)


def test_past_the_range_the_resume_is_refused_with_a_value_error(answers) -> None:
    pin, wheel, _ = answers
    past = [(p, w) for p, w in zip(pin, wheel) if abs(_value(p["value"])) > LIMIT]
    assert len(past) >= 38 * 7
    for p, w in past:
        # The pin resumes, or refuses for a reason of its own (a demoted provider
        # without a chain) with the same ValueError.
        assert p["resume"] in ("ok", "ValueError"), p
        assert w == {"field": p["field"], "value": p["value"], "resume": "ValueError"}, (p, w)
    assert sum(p["resume"] == "ok" for p, _ in past) >= 37 * 7


def test_the_refusal_names_the_field_and_the_range() -> None:
    import asyncio

    sys.path.insert(0, str(PROBE.parent))
    try:
        import test_resume_counter_range_probe as probe
    finally:
        sys.path.remove(str(PROBE.parent))
    snapshot = probe._base()
    snapshot["tool_call_ledger_seq"] = 2**63
    engine = probe._engine()
    before = engine.snapshot()
    with pytest.raises(ValueError, match=r"tool_call_ledger_seq is 9223372036854775808, outside the range"):
        asyncio.run(engine.resume_from_snapshot(snapshot))
    after = engine.snapshot()
    before.pop("run_deadline_elapsed_seconds"), after.pop("run_deadline_elapsed_seconds")
    assert after == before
    # The same field as a decimal string past i64.
    snapshot["tool_call_ledger_seq"] = "9223372036854775808"
    with pytest.raises(ValueError, match=r"tool_call_ledger_seq is 9223372036854775808, outside the range"):
        asyncio.run(engine.resume_from_snapshot(snapshot))
