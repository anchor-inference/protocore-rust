# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The judgement of ``export/scripts/gate_member_parity.py``: a new gap fails, a stale exception fails.

The probes run in the reference's interpreter and the wheel's; this holds the
part that decides, on data of their shape, and the probe of the installed
wheel against the exceptions file.
"""
from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / "export" / "scripts" / "gate_member_parity.py"
PROBE = ROOT / "export" / "scripts" / "_gate_member_probe.py"


def _module():
    spec = importlib.util.spec_from_file_location("gate_member_parity", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


def _exceptions(**over) -> dict:
    base = {
        "expect": 1,
        "rule": [{"id": "abc", "names": ["_abc_impl"], "expect": 1, "reason": "r"}],
        "class": [{"name": "m.C", "names": ["_step"], "loud": "refused", "reason": "why"}],
    }
    base.update(over)
    return base


def _looked(classes: dict, *, steps=None) -> dict:
    return {"classes": classes, "objects": {}, "steps": steps if steps is not None else {"m.C": {"_step": False}},
            "sealed": {}, "has_dict": {}}


_INVENTORY = {"classes": {"m.C": ["_step", "_abc_impl", "json", "x"]}, "objects": {},
              "from_pydantic": {"m.C": ["json"]}}


def test_every_gap_excepted_passes() -> None:
    gaps = {"m.C": {"_step": "AttributeError", "_abc_impl": "AttributeError"}}
    problems, covered = _module().judge(_INVENTORY, _looked(gaps), _exceptions())
    assert problems == []
    assert covered == {"abc": 1, "named": 1, "new": 0}


def test_a_name_a_model_takes_from_pydantic_is_no_exception() -> None:
    # Every native model answers the names of pydantic.BaseModel: one that
    # does not is a new gap like any other.
    gaps = {"m.C": {"_step": "e", "_abc_impl": "e", "json": "AttributeError"}}
    problems, covered = _module().judge(_INVENTORY, _looked(gaps), _exceptions())
    assert covered["new"] == 1
    assert any(p.startswith("new gap: class m.C.json") for p in problems)


def test_the_exceptions_file_has_no_rule_for_pydantic_names() -> None:
    exceptions = tomllib.loads((ROOT / "export" / "gate" / "member_parity.toml").read_text(encoding="utf-8"))
    assert [rule["id"] for rule in exceptions["rule"]] == ["abc"]


def test_a_new_gap_fails() -> None:
    gaps = {"m.C": {"_step": "e", "_abc_impl": "e", "x": "UnbuiltError: x"}}
    problems, covered = _module().judge(_INVENTORY, _looked(gaps), _exceptions())
    assert covered["new"] == 1
    assert any(p.startswith("new gap: class m.C.x") for p in problems)


def test_a_stale_exception_fails_and_so_does_a_wrong_expect() -> None:
    gaps = {"m.C": {"_abc_impl": "e"}}
    problems, _ = _module().judge(_INVENTORY, _looked(gaps), _exceptions())
    assert any("stale exception: class m.C._step" in p for p in problems)
    assert any("exceptions by name: cover 0 gaps, expect = 1" in p for p in problems)


def test_an_exception_the_wheel_does_not_refuse_fails() -> None:
    gaps = {"m.C": {"_step": "e", "_abc_impl": "e"}}
    problems, _ = _module().judge(_INVENTORY, _looked(gaps, steps={}), _exceptions())
    assert any("unbuilt_steps() does not list m.C._step" in p for p in problems)


def test_the_exceptions_file_holds_its_own_counts() -> None:
    exceptions = tomllib.loads((ROOT / "export" / "gate" / "member_parity.toml").read_text(encoding="utf-8"))
    named = sum(len(e["names"]) for e in exceptions["class"]) + sum(len(e["names"]) for e in exceptions["object"])
    assert named == exceptions["expect"]
    assert all(e["loud"] in ("refused", "sealed") and e["reason"].strip()
               for e in exceptions["class"] + exceptions["object"])


def test_every_refused_exception_is_in_the_wheels_table(tmp_path: Path) -> None:
    # The wheel's half of the check on the installed wheel: every exception
    # by name that says `refused` is a row of unbuilt_steps().
    exceptions = tomllib.loads((ROOT / "export" / "gate" / "member_parity.toml").read_text(encoding="utf-8"))
    names = tmp_path / "inventory.json"
    names.write_text(json.dumps({"classes": {}, "objects": {}}), encoding="utf-8")
    out = subprocess.run([sys.executable, "-B", "-P", str(PROBE), "lookup", str(names)],
                         capture_output=True, text=True, check=True)
    steps = json.loads(out.stdout)["steps"]
    for entry in exceptions["class"] + exceptions["object"]:
        if entry["loud"] == "refused":
            cls = entry.get("class", entry["name"])
            assert set(entry["names"]) <= set(steps.get(cls, {})), cls
