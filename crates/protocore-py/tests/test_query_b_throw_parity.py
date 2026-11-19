# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host that throws into a turn's async generator, or closes it, at any of
its ``yield`` points gets what the pin gives.

``test_query_b_throw_probe.py`` iterates every generator of a turn the wheel
builds natively, in the pinned checkout and in the wheel, and at every event
does ``athrow(ValueError)``, ``athrow(GeneratorExit)`` or ``aclose()``: what
the call gave or raised, the events after it, how the stream ended, the
lifecycle coordinates the run fired and what the engine reads afterwards must
be the pin's.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_query_b_throw_probe.py")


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
        import test_query_b_throw_probe as probe
    finally:
        sys.path.pop(0)
    return sorted(probe.GENERATORS)


@pytest.mark.parametrize("generator", _generators())
def test_every_yield_point_answers_a_throw_and_a_close_as_the_pin(answers: tuple[dict, dict],
                                                                  generator: str) -> None:
    pin, wheel = answers
    whole = pin[f"{generator}.whole"]
    assert whole[0] == "ok", whole
    kinds = ("whole", "athrow_value_error", "athrow_generator_exit", "aclose")
    cases = sorted(k for k in pin
                   if k.startswith(f"{generator}.") and k[len(generator) + 1:].split("@")[0] in kinds)
    # Every event of the stream is a yield point the host can throw at.
    assert len(cases) == 1 + 3 * len(whole[1]["events"])
    differ = [k for k in cases if wheel.get(k) != pin[k]]
    assert not differ, {k: {"pin": pin[k], "wheel": wheel.get(k)} for k in differ[:3]}
