# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Assigning to a property of a mutable model, against the pin.

Pydantic's ``__setattr__`` finds a property of the class by name and calls its
setter; one without a setter is an ``AttributeError`` ("property 'x' of 'T'
object has no setter"), where a name that is no field and no property is a
``ValueError``. The properties Pydantic gives every model (``model_fields_set``,
``model_extra``) and those of a Python subclass answer so on native models too.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SCRIPT = textwrap.dedent(
    """
    import json, sys
    if sys.argv[1] != "-":
        sys.path.insert(0, sys.argv[1])
    from protocore.contracts.types import RunState
    from protocore.tools.ask_user import AskUserAnswer
    from protocore.contracts.tool_registry import ToolGroup

    class Sub(RunState):
        _seen: int = 0

        @property
        def read_only(self):
            return 1

        @property
        def settable(self):
            return self.__dict__.get("_s", 0)

        @settable.setter
        def settable(self, value):
            self.__dict__["_s"] = value

    def outcome(call):
        try:
            call()
            return "ok"
        except BaseException as error:
            return type(error).__name__ + ": " + str(error)[:120]

    out = {}
    plain = RunState(run_id="r", tenant_id="t", status="running")
    sub = Sub(run_id="r", tenant_id="t", status="running")
    for name in ("model_fields_set", "model_extra", "model_dump", "model_fields", "nothere", "run_id", "status"):
        out["plain." + name] = outcome(lambda n=name: setattr(plain, n, 1 if n != "status" else "completed"))
    for name in ("read_only", "settable", "model_fields_set", "nothere", "run_id"):
        out["sub." + name] = outcome(lambda n=name: setattr(sub, n, 5))
    out["sub.settable_value"] = sub.settable
    print(json.dumps(out))
    """
)


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _ask(tree: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", "-c", SCRIPT, tree], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-3000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    return _ask(str(_pinned_tree())), _ask("-")


def test_assignment_to_a_property_answers_as_the_pin_does(answers) -> None:
    pin, wheel = answers
    assert wheel == pin


def test_the_asked_cases_include_each_kind(answers) -> None:
    pin, _ = answers
    assert pin["plain.model_fields_set"].startswith("AttributeError: property 'model_fields_set'")
    assert pin["sub.read_only"].startswith("AttributeError: property 'read_only'")
    assert pin["sub.settable"] == "ok" and pin["sub.settable_value"] == 5
    assert pin["plain.nothere"].startswith("ValueError")
