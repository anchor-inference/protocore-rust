# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An outside ``Task.cancel()`` while a turn handles an exception thrown into
it answers as on the pin.

``test_query_b_throw_cancel_probe.py`` throws into the generators of a turn
at every event, once or twice, and cancels the iterating task from an
observer of the first coordinate the turn fires after the throw: the calls'
answers, the events, how the task ended, every coordinate fired (the
cleanup's exactly once) and the engine afterwards must be the pin's.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_query_b_throw_cancel_probe.py")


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
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env,
                         timeout=900)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


def _generators() -> list[str]:
    sys.path.insert(0, str(PROBE.parent))
    try:
        import test_query_b_throw_cancel_probe as probe
    finally:
        sys.path.pop(0)
    return sorted(probe.GENERATORS)


def _cases(answers: dict, generator: str) -> list[str]:
    return sorted(k for k in answers if k.rsplit("@", 1)[0].rsplit(".", 1)[0] == generator)


@pytest.mark.parametrize("generator", _generators())
def test_a_cancel_while_a_thrown_exception_is_handled_ends_the_turn_as_on_the_pin(
    answers: tuple[dict, dict], generator: str
) -> None:
    """``QueryEngine.run`` answers every case as the pin; for every generator
    the coordinates the turn fired (its cleanup each as often as on the pin)
    and the engine afterwards are the pin's wherever the cancellation reached
    the turn at the pin's moment, and the task always ends with the thrown
    error or the cancellation - none is lost. Where the turn's own generators
    are iterated without ``QueryEngine.run`` around them, the cancellation
    may reach the task at an earlier point than on the pin (silent difference
    17 of ``docs/native.md``)."""
    pin, wheel = answers
    cases = _cases(pin, generator)
    assert cases, generator
    if generator.startswith("QueryEngine.run"):
        # A throw ends the run before it fires a coordinate: nothing races,
        # and every answer is the pin's.
        differ = [k for k in cases if wheel.get(k) != pin[k]]
        assert not differ, {k: {"pin": pin[k], "wheel": wheel.get(k)} for k in differ[:2]}
        return
    assert any(pin[k][0] == "ok" and pin[k][1]["cancel_at"] for k in cases), "no case cancelled on the pin"
    for k in cases:
        ours, theirs = wheel[k], pin[k]
        assert ours[0] == theirs[0] == "ok", (k, ours, theirs)
        ours, theirs = ours[1], theirs[1]
        assert ours["cancel_at"] == theirs["cancel_at"], k
        if ours["events"] == theirs["events"] or generator.startswith("_query_raw"):
            assert ours["fired"] == theirs["fired"], (k, ours["fired"], theirs["fired"])
            assert ours["engine"] == theirs["engine"], k
        if ours["cancel_at"]:
            assert ours["ended"][0] == "raised" or "then cancelled" in ours["ended"], (k, ours["ended"])
            assert ours["ended"][1] in ("ValueError", "CancelledError") or ours["ended"][0] == "end", k
