# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A queue list the host assigned takes what another thread of the host appended before the turn read it.

``test_engine_surface_queue_threads_probe.py`` asks the same questions of the
pinned checkout, on the reference interpreter, and of the wheel - for both
ways a turn is polled (by its consumer, and on the runtime alone): an item
another OS thread appended to the list (joined at an event, or inside
``reload_live_control``, right before the steer placement) is placed or left
queued as on the pin. The wheel reads the host's list and places from it in
one hold of the GIL (``engine/state_list.rs``, ``read_queues``), so no item
appended before that read is lost.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_engine_surface_queue_threads_probe.py")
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
    made = ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"
    return os.environ.get("PROTOCORE_REFERENCE_PYTHON") or (str(made) if made.exists() else sys.executable)


def _answers(python: str, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    lines = [json.loads(line) for line in out.stdout.splitlines() if line.startswith("{")]
    return {line["path"]: line["cases"] for line in lines}


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(_reference_python(), str(tree)), _answers(sys.executable)


def test_every_answer_is_the_pins_on_both_paths(answers: tuple[dict, dict]) -> None:
    (pin,), wheel = answers[0].values(), answers[1]
    if set(wheel) != {"consumer", "runtime"}:
        pytest.skip("a build without the turn-path switch")
    for path, cases in wheel.items():
        differ = {k: (pin[k], cases.get(k)) for k in pin if pin[k] != cases.get(k)}
        assert set(cases) == set(pin) and not differ, (path, json.dumps(differ, indent=1)[:6000])


def test_the_pin_answers_what_this_test_is_about(answers: tuple[dict, dict]) -> None:
    (pin,) = answers[0].values()
    assert "from a thread" in pin["another thread, joined at an event"]["history"]
    assert pin["thread in reload_live_control"]["left"] == ["s1"]
