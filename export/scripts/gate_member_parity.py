#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Every name the pin's classes define resolves on the wheel's classes.

``unbuilt_names()`` lists the module-level names the facade binds to a
stand-in; a member of a class the wheel does define (``QueryEngine.
persist_snapshot``, a dataclass default, a private step of a dispatcher) is
not a module-level name, so a class could miss half of its members while the
list stayed empty. This check walks the classes instead:

1. on the pin (the reference's interpreter, the pinned checkout installed),
   ``_gate_member_probe.py inventory`` lists, for every public class of every
   module of the package, the names of the class's dictionary and of every
   base inside the package (with the public names of ``pydantic.BaseModel``
   for a model), kept where ``getattr(cls, name)`` answers; and the same for
   the objects a host builds itself (an engine and its parts, a registry, a
   dispatcher, a hook manager, a provider chain, a window resolver), with the
   instance's own names;
2. on the wheel (the gate's wheel in a venv of its own),
   ``_gate_member_probe.py lookup`` asks each of those names again;
3. every name that does not answer on the wheel must be one
   ``export/gate/member_parity.toml`` excepts - by a rule (``abc``, the
   ``ABCMeta``/``Protocol`` bookkeeping; the names a model takes from
   ``pydantic.BaseModel`` are no rule: every native model answers them)
   or by name for one class or object - and
   every exception must still be a gap (a name that resolves now is a stale
   exception, removed with the change that built it). Each rule states the
   number of gaps it covers (``expect``), and the exceptions by name state
   theirs as a total.

An exception by name says how the wheel refuses a redefinition of the name,
so a host's override is never passed over in silence (``loud``):

* ``refused`` - ``protocore._rs.unbuilt_steps()`` lists the name for the
  class, and the wheel refuses it when it is tried: a subclass defining it
  fails with ``UnbuiltError`` when its class statement runs, and on an
  object of a class with a dictionary a write of the name fails the same way
  and leaves the dictionary without it. Checked by doing both, not by the
  table's flag;
* ``sealed`` - the wheel's class cannot be subclassed and its objects carry
  no dictionary; checked.

    python3 export/scripts/gate_member_parity.py [--reference-python PY] [--wheel-python PY]

Without ``--reference-python`` (or ``PROTOCORE_REFERENCE_PYTHON``) the
reference's venv of the upstream step is used (``target/gate/venv-reference``,
made when it is not this pin's); without ``--wheel-python`` the gate's wheel
(given by ``GATE_WHEELS_FROM`` or built and kept by its key, as the upstream
step takes it) is installed in ``target/gate/venv-member-parity``.

Every row of the table is held to its word the same way, whether or not an
exception names it: each name refused on a subclass, and each name of a row
with ``instance`` refused when written onto an object of the class the probe
builds (a row with ``instance`` for a class it builds no object of fails).

Exit 0 when every gap is excepted and every exception holds; 1 otherwise.
The last lines are the summary block.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "export" / "scripts"
PROBE = SCRIPTS / "_gate_member_probe.py"
EXCEPTIONS = REPO_ROOT / "export" / "gate" / "member_parity.toml"
WHEEL_VENV = REPO_ROOT / "target" / "gate" / "venv-member-parity"
LOUD = ("refused", "sealed")

sys.path.insert(0, str(SCRIPTS))


def _probe(python: str, *args: str, cwd: Path | None = None) -> dict:
    env = {k: v for k, v in os.environ.items() if k not in ("PYTHONPATH", "PYTHONHOME", "PYTHONSTARTUP")}
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    out = subprocess.run([python, "-B", "-P", str(PROBE), *args], capture_output=True, text=True, env=env,
                         cwd=cwd or tempfile.gettempdir())
    if out.returncode != 0:
        raise SystemExit(f"member_parity: the probe failed on {python}:\n{out.stderr[-4000:]}")
    return json.loads(out.stdout)


def _reference_python() -> str:
    given = os.environ.get("PROTOCORE_REFERENCE_PYTHON")
    if given:
        return given
    import run_upstream_tests as up  # noqa: PLC0415 - the gate's own machinery
    from _upstream import pinned_tree, require_held, tree_commit  # noqa: PLC0415

    root = pinned_tree()
    require_held(root)
    env_spec = up._environment()
    return str(up._ensure_reference_venv(REPO_ROOT / "target" / "gate" / "venv-reference", root,
                                         tree_commit(root), env_spec))


def _wheel_python() -> str:
    import run_upstream_tests as up  # noqa: PLC0415

    env_spec = up._environment()
    given = up._given_wheels()
    if given:
        wheel, how = given["gate"]
    else:
        wheel, how = up._obtain_wheel("gate", env_spec["python"], "", up.GATE_WHEEL_FEATURES, up._jobs())
    print(f"member_parity: wheel {wheel.name} ({how})")
    stamp = WHEEL_VENV / "member-parity.json"
    wanted = {"wheel": up._sha256(wheel), "lock": env_spec["lock_sha256"], "python": env_spec["python"]}
    py = WHEEL_VENV / "bin" / "python"
    try:
        if py.exists() and json.loads(stamp.read_text(encoding="utf-8")) == wanted:
            return str(py)
    except (OSError, ValueError):
        pass
    py = up._make_venv(WHEEL_VENV, env_spec["python"], [str(wheel)])
    stamp.write_text(json.dumps(wanted), encoding="utf-8")
    return str(py)


def judge(inventory: dict, looked: dict, exceptions: dict) -> tuple[list[str], dict[str, int]]:
    """The problems (empty when the check passes) and the counts of the summary."""
    problems: list[str] = []
    rules = {rule["id"]: rule for rule in exceptions.get("rule", [])}
    abc = set(rules["abc"]["names"])
    by_class = {}
    for entry in exceptions.get("class", []):
        by_class.setdefault(("class", entry["name"]), []).append(entry)
    for entry in exceptions.get("object", []):
        by_class.setdefault(("object", entry["name"]), []).append(entry)
    covered = {"abc": 0, "named": 0, "new": 0}
    used: set[tuple[str, str, str]] = set()
    for scope, gaps in (("class", looked["classes"]), ("object", looked["objects"])):
        for owner, missing in sorted(gaps.items()):
            for name, why in sorted(missing.items()):
                if name in abc:
                    covered["abc"] += 1
                elif any(name in entry["names"] for entry in by_class.get((scope, owner), [])):
                    covered["named"] += 1
                    used.add((scope, owner, name))
                else:
                    covered["new"] += 1
                    problems.append(f"new gap: {scope} {owner}.{name} ({why})")
    for (scope, owner), entries in sorted(by_class.items()):
        for entry in entries:
            if entry.get("loud") not in LOUD:
                problems.append(f"exception {scope} {owner}: loud = {entry.get('loud')!r}, one of {LOUD}")
            if not str(entry.get("reason", "")).strip():
                problems.append(f"exception {scope} {owner}: no reason")
            for name in entry["names"]:
                if (scope, owner, name) not in used:
                    problems.append(f"stale exception: {scope} {owner}.{name} resolves on the wheel now "
                                    f"(or is not a member of the pin's): remove it")
                problems.extend(_loud_problems(scope, owner, name, entry, looked))
    problems.extend(_table_problems(looked))
    for rule_id in ("abc",):
        if covered[rule_id] != rules[rule_id]["expect"]:
            problems.append(f"rule {rule_id}: covers {covered[rule_id]} gaps, expect = {rules[rule_id]['expect']}")
    if covered["named"] != exceptions["expect"]:
        problems.append(f"exceptions by name: cover {covered['named']} gaps, expect = {exceptions['expect']}")
    return problems, covered


def _loud_problems(scope: str, owner: str, name: str, entry: dict, looked: dict) -> list[str]:
    cls = entry.get("class", owner)
    loud = entry.get("loud")
    if loud == "refused":
        steps = looked["steps"].get(cls, {})
        if name not in steps:
            return [f"loud = refused: unbuilt_steps() does not list {cls}.{name}"]
        tried = looked["refusals"]
        if scope == "object" and looked["has_dict"].get(owner):
            answer = tried["object"].get(cls, {}).get(name, "not tried")
            if answer != "refused":
                return [f"loud = refused: writing {cls}.{name} onto the object the probe built is not refused "
                        f"({answer}), and the object has a dictionary it could be written into"]
    elif loud == "sealed":
        if looked["sealed"].get(cls) is not True:
            return [f"loud = sealed: {cls} can be subclassed or carries a dictionary on the wheel"]
    return []


def _table_problems(looked: dict) -> list[str]:
    """Every name of ``unbuilt_steps()`` refused when it is tried: on a
    subclass, and on an object for a row with ``instance``."""
    problems = []
    tried = looked["refusals"]
    for cls, names in sorted(looked["steps"].items()):
        for name, instance in sorted(names.items()):
            answer = tried["subclass"].get(cls, {}).get(name, "not tried")
            if answer != "refused":
                problems.append(f"refusal: a subclass of {cls} defining {name} is not refused ({answer})")
            if instance:
                answer = tried["object"].get(cls, {}).get(name, "not tried")
                if answer != "refused":
                    problems.append(f"refusal: writing {cls}.{name} onto an object is not refused ({answer})")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--reference-python")
    parser.add_argument("--wheel-python")
    args = parser.parse_args()
    exceptions = tomllib.loads(EXCEPTIONS.read_text(encoding="utf-8"))
    # Absolute without resolving links: a venv's interpreter is a link out of it.
    reference = os.path.abspath(args.reference_python or _reference_python())
    wheel = os.path.abspath(args.wheel_python or _wheel_python())
    inventory = _probe(reference, "inventory")
    with tempfile.TemporaryDirectory() as tmp:
        names = Path(tmp) / "inventory.json"
        names.write_text(json.dumps(inventory), encoding="utf-8")
        looked = _probe(wheel, "lookup", str(names))
    problems, covered = judge(inventory, looked, exceptions)
    for line in problems:
        print(f"member_parity: {line}")
    class_names = sum(len(v) for v in inventory["classes"].values())
    object_names = sum(len(v) for v in inventory["objects"].values())
    print("== member_parity ==")
    print(f"pin         {len(inventory['classes'])} classes ({class_names} names), "
          f"{len(inventory['objects'])} objects ({object_names} names)")
    print(f"excepted    abc {covered['abc']}, by name {covered['named']} "
          f"(every one refused loudly when redefined)")
    print(f"new gaps    {covered['new']}")
    print(f"result      {'PASS' if not problems else 'FAIL'} ({len(problems)} problems)")
    return 0 if not problems else 1


if __name__ == "__main__":
    raise SystemExit(main())
