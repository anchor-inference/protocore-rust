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


def _looked(classes: dict, *, steps=None, refusals=None, has_dict=None) -> dict:
    steps = steps if steps is not None else {"m.C": {"_step": False}}
    if refusals is None:
        # What the wheel answers when every name of the table is refused.
        refusals = {"subclass": {cls: dict.fromkeys(names, "refused") for cls, names in steps.items()},
                    "object": {cls: {n: "refused" for n, on in names.items() if on} for cls, names in steps.items()}}
    return {"classes": classes, "objects": {}, "steps": steps, "refusals": refusals, "sealed": {},
            "has_dict": has_dict or {}}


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


def test_a_row_flagged_for_objects_that_an_object_takes_fails() -> None:
    # The table's flag is no proof: the name written onto a built object
    # must fail, and here it went into the object's dictionary.
    gaps = {"m.C": {"_step": "e", "_abc_impl": "e"}}
    steps = {"m.C": {"_step": True, "_state": True}}
    refusals = {"subclass": {"m.C": {"_step": "refused", "_state": "refused"}},
                "object": {"m.C": {"_step": "refused", "_state": "taken"}}}
    problems, _ = _module().judge(_INVENTORY, _looked(gaps, steps=steps, refusals=refusals), _exceptions())
    assert problems == ["refusal: writing m.C._state onto an object is not refused (taken)"]


def test_a_step_a_subclass_may_define_fails() -> None:
    gaps = {"m.C": {"_step": "e", "_abc_impl": "e"}}
    refusals = {"subclass": {"m.C": {"_step": "taken"}}, "object": {}}
    problems, _ = _module().judge(_INVENTORY, _looked(gaps, refusals=refusals), _exceptions())
    assert problems == ["refusal: a subclass of m.C defining _step is not refused (taken)"]


def test_an_object_exception_is_held_to_the_write_and_not_to_the_flag() -> None:
    inventory = {"classes": {}, "objects": {"C": ["_state"]}, "from_pydantic": {}}
    looked = _looked({}, steps={"m.C": {"_state": True}},
                     refusals={"subclass": {"m.C": {"_state": "refused"}}, "object": {"m.C": {"_state": "taken"}}},
                     has_dict={"C": True})
    looked["objects"] = {"C": {"_state": "AttributeError"}}
    exceptions = _exceptions(expect=1, rule=[{"id": "abc", "names": [], "expect": 0, "reason": "r"}], **{
        "class": [], "object": [{"name": "C", "class": "m.C", "names": ["_state"], "loud": "refused", "reason": "w"}]})
    problems, _ = _module().judge(inventory, looked, exceptions)
    assert any(p.startswith("loud = refused: writing m.C._state onto the object the probe built is not refused (taken)")
               for p in problems), problems


def test_the_installed_wheel_refuses_every_name_of_its_table(tmp_path: Path) -> None:
    # The probe on the installed wheel: every name of every row, tried.
    names = tmp_path / "inventory.json"
    names.write_text(json.dumps({"classes": {}, "objects": {}}), encoding="utf-8")
    out = subprocess.run([sys.executable, "-B", "-P", str(PROBE), "lookup", str(names)],
                         capture_output=True, text=True, check=True)
    looked = json.loads(out.stdout)
    assert looked["refusals"]["object"], "no row with instance was tried"
    assert _module()._table_problems(looked) == []
