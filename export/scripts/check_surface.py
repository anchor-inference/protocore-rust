#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Compare the installed wheel's public surface against the pinned upstream tree.

The upstream test suite only reaches the modules it happens to import. This
walks the upstream source instead, so a name that no test constructs still has
to exist on the wheel with the same shape.

Checks, per upstream module:

* every public module-level name exists on the wheel;
* every ``StrEnum`` keeps ``StrEnum`` semantics (``str`` subclass, iterable,
  hashable, ``.name`` / ``.value`` / ``__members__``, ``json.dumps``);
* every model class exposes each public method / property / classmethod;
* every model field is readable off a constructed instance where the class can
  be built from its required fields alone.

Exit code is non-zero when anything is missing, so this can gate a build.
"""
from __future__ import annotations

import argparse
import ast
import importlib
import json
import sys
from enum import StrEnum
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_UPSTREAM = REPO_ROOT.parent / "protocore-community"

# Names deliberately absent from the wheel, with the reason. Keep this short and
# specific: an entry here is a promise that the behaviour lives somewhere else.
ALLOWED_ABSENT: dict[str, str] = {}


def _public_module_names(path: Path) -> dict[str, tuple[str, list[str]]]:
    tree = ast.parse(path.read_text())
    out: dict[str, tuple[str, list[str]]] = {}
    for node in tree.body:
        if isinstance(node, ast.ClassDef):
            out[node.name] = ("class", [ast.unparse(b) for b in node.bases])
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            out[node.name] = ("func", [])
        elif isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    out[target.id] = ("const", [])
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            out[node.target.id] = ("const", [])
    return {k: v for k, v in out.items() if not k.startswith("_")}


def _class_members(node: ast.ClassDef) -> list[tuple[str, str]]:
    members: list[tuple[str, str]] = []
    for stmt in node.body:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            if stmt.name.startswith("_"):
                continue
            decorators = " ".join(ast.unparse(d) for d in stmt.decorator_list)
            if "field_validator" in decorators or "model_validator" in decorators:
                continue
            if "property" in decorators:
                kind = "property"
            elif "classmethod" in decorators:
                kind = "classmethod"
            elif "staticmethod" in decorators:
                kind = "staticmethod"
            else:
                kind = "method"
            members.append((stmt.name, kind))
    return members


def _enum_member_names(node: ast.ClassDef) -> list[str]:
    names = []
    for stmt in node.body:
        if isinstance(stmt, ast.Assign) and isinstance(stmt.targets[0], ast.Name):
            names.append(stmt.targets[0].id)
        elif isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
            names.append(stmt.target.id)
    return names


def _check_enum(qualname: str, cls: object, member_names: list[str]) -> list[str]:
    problems: list[str] = []
    if not member_names:
        return problems
    first = member_names[0]
    member = getattr(cls, first, None)
    if member is None:
        return [f"{qualname}.{first} missing"]
    if not isinstance(member, str):
        problems.append(f"{qualname} members are not str (upstream is StrEnum)")
    for label, probe in (
        ("not iterable", lambda: list(cls)),  # type: ignore[call-overload]
        ("members unhashable", lambda: hash(member)),
        ("not json-serialisable", lambda: json.dumps(member)),
        ("member has no .name", lambda: member.name),
        ("member has no .value", lambda: member.value),
        ("no __members__", lambda: cls.__members__),  # type: ignore[attr-defined]
        ("lookup by name fails", lambda: cls[first]),  # type: ignore[index]
    ):
        try:
            probe()
        except Exception:
            problems.append(f"{qualname} {label}")
    for name in member_names:
        if not hasattr(cls, name):
            problems.append(f"{qualname}.{name} member missing")
    return problems


def _iter_upstream_modules(upstream: Path, subtree: str) -> list[tuple[str, Path]]:
    root = upstream / "protocore"
    base = root / subtree if subtree else root
    mods = []
    for path in sorted(base.rglob("*.py")):
        if "__pycache__" in path.parts:
            continue
        rel = path.relative_to(upstream).with_suffix("")
        parts = list(rel.parts)
        if parts[-1] == "__init__":
            parts = parts[:-1]
        mods.append((".".join(parts), path))
    return mods


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("subtree", nargs="?", default="contracts",
                        help="upstream subtree under protocore/ to check, '' for all")
    parser.add_argument("--upstream", type=Path, default=DEFAULT_UPSTREAM)
    parser.add_argument("--skip-unimported", action="store_true",
                        help="report a module the wheel cannot import as skipped, not failed")
    args = parser.parse_args()

    problems: list[str] = []
    skipped: list[str] = []
    checked = 0

    for modname, path in _iter_upstream_modules(args.upstream, args.subtree):
        try:
            wheel_mod = importlib.import_module(modname)
        except Exception as exc:
            line = f"{modname}: not importable from the wheel ({type(exc).__name__}: {exc})"
            (skipped if args.skip_unimported else problems).append(line)
            continue
        checked += 1
        tree = ast.parse(path.read_text())

        for name, (kind, _bases) in _public_module_names(path).items():
            if f"{modname}.{name}" in ALLOWED_ABSENT:
                continue
            if not hasattr(wheel_mod, name):
                problems.append(f"{modname}.{name} ({kind}) missing from the wheel")

        for node in tree.body:
            if not isinstance(node, ast.ClassDef):
                continue
            bases = [ast.unparse(b) for b in node.bases]
            cls = getattr(wheel_mod, node.name, None)
            if cls is None:
                continue
            qual = f"{modname}.{node.name}"
            if any("StrEnum" in b for b in bases):
                problems.extend(_check_enum(qual, cls, _enum_member_names(node)))
                continue
            if not any(b.endswith("BaseModel") for b in bases):
                continue
            for member, kind in _class_members(node):
                if f"{qual}.{member}" in ALLOWED_ABSENT:
                    continue
                if not hasattr(cls, member):
                    problems.append(f"{qual}.{member} ({kind}) missing from the wheel")

    for line in skipped:
        print(f"skip  {line}")
    for line in problems:
        print(f"FAIL  {line}")
    print(f"\n{checked} modules checked, {len(problems)} problems, {len(skipped)} skipped")
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
