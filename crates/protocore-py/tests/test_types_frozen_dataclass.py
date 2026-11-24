# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Assigning to, and deleting, an attribute of a native frozen dataclass.

The pin's answers come from its own classes in a child interpreter. A field is
always refused with ``FrozenInstanceError``; any other name is refused with
``FrozenInstanceError`` too on a class declared without slots (the generated
method's ``type(self) is cls`` test passes). On a ``slots=True`` class it is the
``TypeError`` of the method's ``super(cls, self)`` call up to CPython 3.14 (the
class was rebuilt, and the method still names the old one) and, from 3.15, whose
method no longer calls ``super()``, ``FrozenInstanceError`` as well.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SAMPLES = {
    # (module, class, constructor arguments)
    "CacheBreakpoint": ("protocore.contracts.llm", "CacheBreakpoint", [1, "x", "r"]),
    "PendingInterrupt": ("protocore.contracts.interrupt", "PendingInterrupt", ["i", "k", "t"]),
    "InterruptResolution": ("protocore.contracts.interrupt", "InterruptResolution", ["i", "allow"]),
    "ToolDeferral": ("protocore.runtime.tool_deferral", "ToolDeferral", []),
}

SCRIPT = textwrap.dedent(
    """
    import dataclasses, importlib, json, sys
    sys.path.insert(0, sys.argv[1]) if len(sys.argv) > 1 and sys.argv[1] != "-" else None
    samples = json.loads(sys.argv[2])
    out = {}
    for key, (module, name, args) in samples.items():
        cls = getattr(importlib.import_module(module), name)
        obj = cls(*args)
        first = dataclasses.fields(cls)[0].name
        row = {"slots": bool(cls.__dataclass_params__.slots)}
        def run(label, call):
            try:
                call()
                row[label] = "ok"
            except BaseException as error:
                row[label] = type(error).__name__ + ": " + str(error)
        run("set_field", lambda: setattr(obj, first, 1))
        run("set_unknown", lambda: setattr(obj, "unknown", 1))
        run("set_private", lambda: setattr(obj, "_hidden", 1))
        run("del_field", lambda: delattr(obj, first))
        run("del_unknown", lambda: delattr(obj, "unknown"))
        row["first"] = first
        out[key] = row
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
    out = subprocess.run(
        [sys.executable, "-P", "-c", SCRIPT, tree, json.dumps(SAMPLES)], capture_output=True, text=True, env=env
    )
    assert out.returncode == 0, out.stderr[-3000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    return _ask(str(_pinned_tree())), _ask("-")


def test_the_samples_cover_both_kinds(answers) -> None:
    pin, _ = answers
    assert {row["slots"] for row in pin.values()} == {True, False}


@pytest.mark.parametrize("key", sorted(SAMPLES))
def test_a_frozen_dataclass_refuses_assignment_and_deletion_as_the_pin_does(answers, key: str) -> None:
    pin, wheel = answers
    assert wheel[key] == pin[key]


def test_a_class_without_slots_refuses_an_unknown_name_as_frozen(answers) -> None:
    _, wheel = answers
    row = wheel["ToolDeferral"]
    assert row["set_unknown"] == "FrozenInstanceError: cannot assign to field 'unknown'"
    assert row["del_unknown"] == "FrozenInstanceError: cannot delete field 'unknown'"
    slotted = wheel["CacheBreakpoint"]
    if sys.version_info >= (3, 15):
        assert slotted["set_unknown"] == "FrozenInstanceError: cannot assign to field 'unknown'"
        assert slotted["del_unknown"] == "FrozenInstanceError: cannot delete field 'unknown'"
    else:
        assert slotted["set_unknown"].startswith("TypeError: super(type, obj)")
