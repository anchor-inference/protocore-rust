# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A list a host assigns to a live-control queue is the queue, as on the pin.

``test_engine_surface_queue_alias_probe.py`` asks the same questions of the
pinned checkout, on the reference interpreter, and of the wheel: the host's
list read back as the attribute, what it appends reaching the turn (between
turns and while one runs), the turn's own assignment leaving the host with
the old list, a snapshot, a re-arm, and no warning on the way.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_engine_surface_queue_alias_probe.py")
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
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(_reference_python(), str(tree)), _answers(sys.executable)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel)
    differ = {k: (pin[k], wheel.get(k)) for k in pin if pin[k] != wheel.get(k)}
    assert not differ, json.dumps(differ, indent=1)[:6000]


def test_no_answer_warns_or_raises(answers: tuple[dict, dict]) -> None:
    _, wheel = answers
    assert all(not answer["warned"] and "raised" not in answer for answer in wheel.values()), wheel


def test_the_assigned_list_is_the_queue_without_a_warning() -> None:
    import warnings

    from protocore.runtime import live_control

    from test_engine_surface_queue_alias_probe import engine

    e = engine()
    queue = [{"id": "a", "text": "one"}]
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        e._steer_queue = queue
        queue.append({"id": "b", "text": "two"})
        assert e._steer_queue is queue
        assert [item.id for item in live_control.queued_items(e)] == ["a", "b"]

