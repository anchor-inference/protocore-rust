# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A level assigned without ``setLevel`` decides which records of native
code reach ``logging`` as it decides the pin's.

``test_bridge_log_levels_assigned_probe.py`` runs turns that log around
``logger.level = ...``, ``logger.disabled = ...`` and ``root.level = ...``
in the pinned checkout and in the wheel: the records each turn delivered,
by logger and level, must be the pin's.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_bridge_log_levels_assigned_probe.py")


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
                         timeout=300)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


def _cases() -> list[str]:
    sys.path.insert(0, str(PROBE.parent))
    try:
        import test_bridge_log_levels_assigned_probe as probe
    finally:
        sys.path.pop(0)
    return sorted(probe.CASES)


@pytest.mark.parametrize("case", _cases())
def test_the_records_a_turn_delivers_after_an_assigned_level_are_the_pins(answers: tuple[dict, dict],
                                                                         case: str) -> None:
    pin, wheel = answers
    assert wheel[case] == pin[case]
