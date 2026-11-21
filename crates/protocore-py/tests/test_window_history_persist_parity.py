# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``persist_history`` and ``OrderedHistoryPersister`` against the pin, through a recording store.

``test_window_history_persist_probe.py`` plays the same scenarios on the
pinned checkout, on the reference interpreter, and on the wheel: rounds that
grow the history by assignment, ``append`` and ``extend``, with and without a
host stamping the messages it wrote; rewrites (a message replaced, the
history shortened or emptied, the marker forgotten); a checkpoint with
nothing appended; a store that raises or disowns its write; the engine's
``persist_history_delta`` replaced, removed and not callable; a
``HistoryPersister`` that only writes whole; an ordered persister whose
store's ``append_messages`` is replaced on the instance and drops one round
(written by the next), drops the last round of a run (repaired with nothing
after it), refuses everything, or is cancelled; and real turns, text and
tool rounds. Every call the store saw, in order, with the delta it was
handed and what the module logged, must be the pin's.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_window_history_persist_probe.py")
ROOT = Path(__file__).resolve().parents[3]


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _reference_python() -> str:
    """The reference interpreter of the gate, when it is made; this one otherwise
    (the pinned tree first on its path either way)."""
    made = ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"
    return os.environ.get("PROTOCORE_REFERENCE_PYTHON") or (str(made) if made.exists() else sys.executable)


def _answers(python: str, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(_reference_python(), str(tree)), _answers(sys.executable)


def _cases() -> list[str]:
    sys.path.insert(0, str(PROBE.parent))
    try:
        import test_window_history_persist_probe as probe
    finally:
        sys.path.pop(0)
    return sorted(probe.CASES)


def test_every_scenario_is_played_on_both(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel) == set(_cases())
    died = {k: v[-1] for k, v in {**pin, **wheel}.items() if v and v[-1][0] == "died"}
    assert not died, died


def test_the_pin_appends_after_a_stamped_round(answers: tuple[dict, dict]) -> None:
    """The matrix asks what it means to: the pin hands a stamped history over as appends."""
    pin, _ = answers
    deltas = [e for e in pin["append_rounds_stamped"] if e[0] == "delta"]
    assert [d[1] for d in deltas] == [True] + [False] * 5
    dropped = pin["ordered_dropped_round_written_by_next"]
    assert [e[1] for e in dropped if e[0] == "append_calls"] == [28]
    assert ["store.append.raises", ["user:m20"]] in dropped


@pytest.mark.parametrize("case", _cases())
def test_the_store_is_called_as_on_the_pin(answers: tuple[dict, dict], case: str) -> None:
    pin, wheel = answers
    assert wheel[case] == pin[case], json.dumps({"pin": pin[case], "wheel": wheel[case]}, indent=1)[:6000]
