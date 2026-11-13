#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The pin's engine inventory: what its re-arm and snapshot tests classify.

``test_rearm_state_inventory.py`` and ``test_snapshot_state_inventory.py``
read the source of ``QueryEngine.__init__``, ``snapshot``,
``resume_from_snapshot`` and ``_restore_provider_chain_position`` (and the
whole package) to list the ``self.X`` / ``engine.X`` they touch, then hold
each to a classification. The native engine has no such source, so the
crate's inventory tests hold the native classification to these lists
instead, read here from the pinned checkout with the same walks (``ast``
only, nothing is imported):

* ``preserved``, ``attached_kept``, ``attached_dropped``: the engine's
  ``_REARM_PRESERVED_ATTRS`` / ``_REARM_ATTACHED_KEPT`` /
  ``_REARM_ATTACHED_DROPPED``;
* ``constructor``: every ``self.X`` ``__init__`` assigns, in source order;
* ``attached``: every ``engine.X = ...`` / ``setattr(engine, "X", ...)`` of
  the package outside the constructor's names;
* ``reset_on_rearm``: the re-arm test's ``_RESET_ON_REARM``;
* ``snapshot_reads``: every ``self.X`` ``snapshot()`` reads;
* ``restore_targets``: every ``self.X`` the resume assigns;
* ``process_local`` / ``restored_by_helper``: the keys of the snapshot
  test's ``_PROCESS_LOCAL`` / ``_RESTORED_BY_HELPER``.

    python3 export/gate/golden_cases/engine_inventory.py --write   # record
    python3 export/gate/golden_cases/engine_inventory.py --check   # compare with the file
"""

from __future__ import annotations

import argparse
import ast
import json
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
OUT = ROOT / "export" / "gate" / "golden" / "engine_inventory.json"


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    import _upstream  # noqa: PLC0415

    return _upstream.pinned_tree()


def _engine_class(pin: Path) -> ast.ClassDef:
    tree = ast.parse((pin / "protocore" / "runtime" / "query_engine.py").read_text(encoding="utf-8"))
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == "QueryEngine":
            return node
    raise SystemExit("QueryEngine is not in the pin's runtime/query_engine.py")


def _method(cls: ast.ClassDef, name: str) -> ast.AST:
    for node in cls.body:
        if isinstance(node, ast.FunctionDef | ast.AsyncFunctionDef) and node.name == name:
            return node
    raise SystemExit(f"QueryEngine.{name} is not in the pin")


def _class_set(cls: ast.ClassDef, name: str) -> list[str]:
    """The string literals of a class constant ``frozenset({...})`` / ``frozenset([...])``."""
    for node in cls.body:
        target = node.target if isinstance(node, ast.AnnAssign) else (
            node.targets[0] if isinstance(node, ast.Assign) and len(node.targets) == 1 else None
        )
        if isinstance(target, ast.Name) and target.id == name and node.value is not None:
            return sorted(
                {n.value for n in ast.walk(node.value) if isinstance(n, ast.Constant) and isinstance(n.value, str)}
            )
    raise SystemExit(f"QueryEngine.{name} is not in the pin")


def _assigned_self(fn: ast.AST) -> list[str]:
    found: list[str] = []
    for node in ast.walk(fn):
        if isinstance(node, ast.Assign):
            targets = list(node.targets)
        elif isinstance(node, ast.AnnAssign | ast.AugAssign):
            targets = [node.target]
        else:
            continue
        for target in targets:
            for sub in ast.walk(target):
                if (
                    isinstance(sub, ast.Attribute)
                    and isinstance(sub.value, ast.Name)
                    and sub.value.id == "self"
                    and sub.attr not in found
                ):
                    found.append(sub.attr)
    return found


def _read_self(fn: ast.AST) -> list[str]:
    return sorted(
        {
            node.attr
            for node in ast.walk(fn)
            if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id == "self"
        }
    )


def _attached(pin: Path, constructor: list[str]) -> list[str]:
    found: set[str] = set()
    for path in sorted((pin / "protocore").rglob("*.py")):
        tree = ast.parse(path.read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            if isinstance(node, ast.Assign):
                targets = node.targets
            elif isinstance(node, ast.AnnAssign | ast.AugAssign):
                targets = [node.target]
            elif (
                isinstance(node, ast.Call)
                and isinstance(node.func, ast.Name)
                and node.func.id == "setattr"
                and len(node.args) >= 2
                and isinstance(node.args[0], ast.Name)
                and node.args[0].id == "engine"
                and isinstance(node.args[1], ast.Constant)
                and isinstance(node.args[1].value, str)
            ):
                found.add(node.args[1].value)
                continue
            else:
                continue
            for target in targets:
                if isinstance(target, ast.Attribute) and isinstance(target.value, ast.Name) and target.value.id == "engine":
                    found.add(target.attr)
    return sorted(found - set(constructor))


def _test_constant(path: Path, name: str) -> list[str]:
    """The string keys (a dict) or members (a frozenset) of a module constant of a test."""
    tree = ast.parse(path.read_text(encoding="utf-8"))
    for node in tree.body:
        target = node.target if isinstance(node, ast.AnnAssign) else (
            node.targets[0] if isinstance(node, ast.Assign) and len(node.targets) == 1 else None
        )
        if not (isinstance(target, ast.Name) and target.id == name and node.value is not None):
            continue
        value = node.value
        if isinstance(value, ast.Dict):
            return sorted(k.value for k in value.keys if isinstance(k, ast.Constant))
        return sorted(
            {n.value for n in ast.walk(value) if isinstance(n, ast.Constant) and isinstance(n.value, str)}
        )
    raise SystemExit(f"{name} is not in {path.name}")


def build() -> dict[str, list[str]]:
    pin = _pinned_tree()
    cls = _engine_class(pin)
    tests = pin / "tests" / "unit" / "runtime"
    constructor = _assigned_self(_method(cls, "__init__"))
    restore: list[str] = []
    for name in ("resume_from_snapshot", "_restore_provider_chain_position"):
        for attr in _assigned_self(_method(cls, name)):
            if attr not in restore:
                restore.append(attr)
    return {
        "preserved": _class_set(cls, "_REARM_PRESERVED_ATTRS"),
        "attached_kept": _class_set(cls, "_REARM_ATTACHED_KEPT"),
        "attached_dropped": _class_set(cls, "_REARM_ATTACHED_DROPPED"),
        "constructor": constructor,
        "attached": _attached(pin, constructor),
        "reset_on_rearm": _test_constant(tests / "test_rearm_state_inventory.py", "_RESET_ON_REARM"),
        "snapshot_reads": _read_self(_method(cls, "snapshot")),
        "restore_targets": sorted(restore),
        "process_local": _test_constant(tests / "test_snapshot_state_inventory.py", "_PROCESS_LOCAL"),
        "restored_by_helper": _test_constant(tests / "test_snapshot_state_inventory.py", "_RESTORED_BY_HELPER"),
    }


def render(data: dict[str, list[str]]) -> str:
    return json.dumps(data, ensure_ascii=False, indent=1, sort_keys=False) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    text = render(build())
    if args.write:
        OUT.write_text(text, encoding="utf-8")
        print(f"wrote {OUT.relative_to(ROOT)}")
        return 0
    if OUT.read_text(encoding="utf-8") != text:
        print(f"FAIL  {OUT.relative_to(ROOT)} is not what the pin gives; run --write")
        return 1
    print(f"ok    {OUT.relative_to(ROOT)}: the pin's engine inventory")
    return 0


if __name__ == "__main__":
    sys.exit(main())
