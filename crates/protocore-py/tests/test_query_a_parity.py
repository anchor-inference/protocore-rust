# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The query-a names of ``protocore.runtime.query`` against the pin.

``test_query_a_probe.py`` asks the same questions of the pinned checkout and
of the wheel: every answer - the value, the exception and its message, what
the call left on the engine - must be the pin's. Every name of the area's
fragment is asked at least once, and none of them is a stand-in.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_query_a_probe.py")
ROOT = Path(__file__).resolve().parents[3]
FRAGMENT = ROOT / "export" / "facade" / "native.d" / "query-a.toml"


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _answers(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


# Differences that are answered, not silent: the wheel's exact answer is pinned here.
KNOWN_DIFFERENT = {
    # An engine that is not the native QueryEngine is refused before anything is read
    # (the pin fails on the first attribute it reads); loud on both sides.
    "eng.not_an_engine": ["raised", "TypeError", "expected the native QueryEngine, got object"],
    # The same for an async generator: refused when it is made, where the pin's fails at its first step.
    "gen.not_an_engine": ["raised", "TypeError", "expected the native QueryEngine, got object"],
    # PyO3 words the arity error ("1 positional arguments"); docs/native.md, difference 14.
    "eng.run_work_tokens.positional": [
        "raised", "TypeError", "_charge_run_work_tokens() takes 1 positional arguments but 3 were given"],
    "fn.insert.positional": [
        "raised", "TypeError", "_insert_tool_result_after_use() takes 1 positional arguments but 4 were given"],
    "fn.visibility.positional": [
        "raised", "TypeError", "_content_block_visibility() takes 1 positional arguments but 2 were given"],
    # With policies of the host installed, the pin merges them into _CORE_TURN_POLICIES; the wheel's
    # core policies are native and are not handed to the host as a registry, so merging them there is
    # refused (the turn itself merges them natively). Loud.
    "round.effective_policies.installed": [
        "raised", "UnbuiltError",
        "_CORE_TURN_POLICIES.merged_with is not built yet: the core's turn policies are the native ones, "
        "which are not handed to the host as policy objects"],
}


def test_every_answer_is_the_pins(answers) -> None:
    pin, wheel = answers
    assert pin.keys() == wheel.keys()
    wrong = {name: {"pin": pin[name], "wheel": wheel[name]} for name in pin
             if pin[name] != wheel[name] and wheel[name] != KNOWN_DIFFERENT.get(name)}
    assert not wrong, json.dumps(wrong, indent=1, ensure_ascii=False)


def test_every_listed_difference_is_still_one(answers) -> None:
    pin, wheel = answers
    for name, value in KNOWN_DIFFERENT.items():
        assert pin[name] != wheel[name] == value, name


def _names() -> list[str]:
    return [n.rsplit(".", 1)[1] for n in tomllib.loads(FRAGMENT.read_text())["names"]]


def test_every_name_of_the_area_is_asked() -> None:
    probe = PROBE.read_text()
    missing = [n for n in _names() if n not in probe]
    assert not missing, missing


def test_no_name_of_the_area_is_a_stand_in() -> None:
    import protocore._rs as rs
    import protocore.runtime.query as q

    unbuilt = set(rs.unbuilt_names())
    left = [n for n in _names() if f"protocore.runtime.query.{n}" in unbuilt]
    assert not left, left
    for name in _names():
        getattr(q, name)
