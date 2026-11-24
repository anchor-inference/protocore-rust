# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The raw turn streams against the pin.

``test_query_b_raw_probe.py`` drives ``_query_raw`` and
``_stream_one_assistant_message`` in the pinned checkout and in the wheel:
the events in the order they came, with their types and payloads, how the
stream ended (an end, a close, a stop, a cancellation, a provider's failure)
and what the engine reads afterwards must be the pin's.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_query_b_raw_probe.py")


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _answers(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    # Every stream of the probe has its own deadline (``DEADLINE_S``); this
    # one bounds the whole run, a hang outside a stream included.
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env,
                         timeout=600)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


def _probe():
    sys.path.insert(0, str(PROBE.parent))
    try:
        import test_query_b_raw_probe as probe
    finally:
        sys.path.pop(0)
    return probe


def _cases() -> list[str]:
    return sorted(_probe().CASES)


@pytest.mark.parametrize("case", _cases())
def test_the_raw_stream_is_the_pins(answers: tuple[dict, dict], case: str) -> None:
    pin, wheel = answers
    assert pin[case][0] == "ok", pin[case]
    assert wheel[case] == pin[case]


def test_the_raw_stream_is_not_projected(answers: tuple[dict, dict]) -> None:
    """The stamp of the public boundary is not on the raw terminal stop, and
    gated delivery does not hold the raw reader envelope."""
    _, wheel = answers
    for case in ("_query_raw.text", "_query_raw.gated", "_stream_one_assistant_message.gated",
                 "_query_raw.subagent_batch"):
        events = wheel[case][1]["events"]
        stop = events[-1]
        assert stop[0] == "message_stop"
        assert "outcome" not in stop[1]
        assert "content_block_delta" in [kind for kind, _ in events]


def test_a_registry_does_not_read_the_audit_of_one_freed_before_it() -> None:
    """The audit of a case is found by the ``id`` of its registry; a registry
    freed before it must not leave its payloads under an ``id`` the next one
    is made at, or a case answers with the run_finalize of an earlier case
    whenever the allocator reuses the address (CPython 3.12 did in about one
    run of five)."""
    probe = _probe()
    for _ in range(256):
        registry = probe.finalize_audit()
        assert probe.FINALIZED[id(registry)] == []
        probe.FINALIZED[id(registry)].append({"stale": True})
        del registry
