#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Read off the pin what the engine's Python object has to answer for.

Two tables, both written from the pinned checkout's syntax (nothing of it is
imported), sorted, so a table is a function of the pin alone:

``export/surface/host_attrs.toml``
    Every name the package reads or writes on an engine with
    ``getattr``/``hasattr``/``setattr(<engine>, <name>, ...)`` (an expression
    naming an engine: ``engine``, ``self._engine``, ``parent_engine``...;
    the name a literal or a module's string constant), and every method of
    ``QueryEngine`` the pin's tests replace on an instance (``engine.<method>
    = ...`` or ``monkeypatch.setattr(engine, "<method>", ...)``). For each:
    where it is read (``file:line``), what the reader does with it (the
    calls made through the value), what the reader takes when it is absent
    (the ``getattr`` default), and its kind:

    * ``host`` - ``QueryEngine`` never sets it; it exists only when the host
      put it on the engine;
    * ``lazy`` - set outside ``__init__`` (and possibly deleted again);
    * ``state`` - a field ``__init__`` sets;
    * ``port`` - a collaborator ``__init__`` takes as a parameter;
    * ``seam`` - a method the tests replace on an instance.

    ``host``, ``lazy`` and ``seam`` names get a bit of the engine's
    host-attribute mask, in table order: the native turn tests the bit
    without the GIL where the pin calls ``getattr``.

``export/surface/query_private.toml``
    Every private name (``_x``) the pin's tests import from
    ``protocore.runtime.query`` or read off a module bound to it, with the
    kind of its definition there (``function``, ``coroutine``, ``asyncgen``,
    ``class``, ``value``, or ``import`` for a name the module re-exports),
    its signature and how many test files reach it.

``crates/protocore-py/src/engine/pin_surface.rs``
    The same, for the binding: the mask's names and bits, the names only a
    host sets, every member of the pin's ``QueryEngine`` (what the engine
    answers ``UnbuiltError`` for until it is built) and the fields of
    ``QueryEngineConfig`` in order.

    python3 export/scripts/scan_host_attrs.py --write
    python3 export/scripts/scan_host_attrs.py --check   # the gate's check
"""
from __future__ import annotations

import argparse
import ast
import sys
from collections import defaultdict
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _upstream import pin, pinned_tree  # noqa: E402

HOST_ATTRS = REPO_ROOT / "export" / "surface" / "host_attrs.toml"
QUERY_PRIVATE = REPO_ROOT / "export" / "surface" / "query_private.toml"
PIN_SURFACE = REPO_ROOT / "crates" / "protocore-py" / "src" / "engine" / "pin_surface.rs"
CONFIG_CLASS = "QueryEngineConfig"
ENGINE_MODULE = Path("protocore") / "runtime" / "query_engine.py"
QUERY_MODULE = "protocore.runtime.query"
SCANNED = Path("protocore") / "runtime"
TESTS = Path("tests")
ENGINE_CLASS = "QueryEngine"
#: Kinds whose names take a bit of the engine's host-attribute mask.
MASKED_KINDS = ("host", "lazy", "seam")
#: The mask is one 64-bit word.
MASK_BITS = 64


def _parse(path: Path) -> ast.Module | None:
    try:
        return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except (SyntaxError, UnicodeDecodeError):
        return None


def _names_engine(expr: ast.expr) -> bool:
    """Whether ``expr`` is a name or attribute that names an engine."""
    if isinstance(expr, ast.Name):
        return "engine" in expr.id
    if isinstance(expr, ast.Attribute):
        return "engine" in expr.attr
    return False


def _parents(tree: ast.AST) -> dict[ast.AST, ast.AST]:
    out: dict[ast.AST, ast.AST] = {}
    for node in ast.walk(tree):
        for child in ast.iter_child_nodes(node):
            out[child] = node
    return out


def _enclosing_function(node: ast.AST, parents: dict[ast.AST, ast.AST]) -> ast.AST | None:
    cur = parents.get(node)
    while cur is not None and not isinstance(cur, (ast.FunctionDef, ast.AsyncFunctionDef)):
        cur = parents.get(cur)
    return cur


def _uses(call: ast.Call, parents: dict[ast.AST, ast.AST]) -> list[str]:
    """The calls the reader makes through the value ``call`` returned."""
    parent = parents.get(call)
    if isinstance(parent, ast.Call) and parent.func is call:
        outer = parents.get(parent)
        text = ast.unparse(parent)
        return [f"await {text}" if isinstance(outer, ast.Await) else text]
    bound: str | None = None
    if isinstance(parent, ast.Assign) and len(parent.targets) == 1 and isinstance(parent.targets[0], ast.Name):
        bound = parent.targets[0].id
    elif isinstance(parent, ast.AnnAssign) and isinstance(parent.target, ast.Name):
        bound = parent.target.id
    elif isinstance(parent, ast.NamedExpr):
        bound = parent.target.id
    if bound is None:
        return []
    scope = _enclosing_function(call, parents)
    if scope is None:
        return []
    found: list[str] = []
    for node in ast.walk(scope):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == bound:
            text = ast.unparse(node)
            found.append(f"await {text}" if isinstance(parents.get(node), ast.Await) else text)
    return found


def _str_constants(tree: ast.Module) -> dict[str, str]:
    """Top-level ``NAME = "text"`` (annotated or not) of a module."""
    out: dict[str, str] = {}
    for node in tree.body:
        target = None
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            target = node.targets[0]
        elif isinstance(node, ast.AnnAssign) and node.value is not None:
            target = node.target
        if (
            isinstance(target, ast.Name)
            and isinstance(node.value, ast.Constant)
            and isinstance(node.value.value, str)
        ):
            out[target.id] = node.value.value
    return out


def _attr_name(expr: ast.expr, constants: dict[str, str]) -> str | None:
    """The attribute a ``getattr``/``setattr`` names: a literal or a module constant."""
    if isinstance(expr, ast.Constant) and isinstance(expr.value, str):
        return expr.value
    if isinstance(expr, ast.Name):
        return constants.get(expr.id)
    return None


def _engine_class(root: Path) -> ast.ClassDef:
    tree = _parse(root / ENGINE_MODULE)
    if tree is None:
        raise SystemExit(f"{ENGINE_MODULE} does not parse at the pin")
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == ENGINE_CLASS:
            return node
    raise SystemExit(f"{ENGINE_MODULE} has no class {ENGINE_CLASS}")


def _self_targets(fn: ast.AST) -> set[str]:
    out: set[str] = set()
    for node in ast.walk(fn):
        targets: list[ast.expr] = []
        if isinstance(node, ast.Assign):
            targets = list(node.targets)
        elif isinstance(node, (ast.AnnAssign, ast.AugAssign)):
            targets = [node.target]
        for t in targets:
            if isinstance(t, ast.Attribute) and isinstance(t.value, ast.Name) and t.value.id == "self":
                out.add(t.attr)
    return out


def _engine_members(cls: ast.ClassDef) -> tuple[set[str], set[str], set[str], set[str], set[str]]:
    """(ports, state, lazily set, deleted, methods) of the engine class."""
    init = next(
        n for n in cls.body if isinstance(n, ast.FunctionDef) and n.name == "__init__"
    )
    params = {a.arg for a in init.args.args + init.args.kwonlyargs}
    ports: set[str] = set()
    for node in ast.walk(init):
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            value = node.value
            for t in targets:
                if (
                    isinstance(t, ast.Attribute)
                    and isinstance(t.value, ast.Name)
                    and t.value.id == "self"
                    and isinstance(value, ast.Name)
                    and value.id in params
                ):
                    ports.add(t.attr)
    state = _self_targets(init) - ports
    methods = {
        n.name for n in cls.body if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))
    }
    later: set[str] = set()
    deleted: set[str] = set()
    for fn in cls.body:
        if isinstance(fn, (ast.FunctionDef, ast.AsyncFunctionDef)) and fn.name != "__init__":
            later |= _self_targets(fn)
            for node in ast.walk(fn):
                if isinstance(node, ast.Delete):
                    for t in node.targets:
                        if isinstance(t, ast.Attribute) and isinstance(t.value, ast.Name) and t.value.id == "self":
                            deleted.add(t.attr)
    lazy = (later | deleted) - state - ports
    return ports, state, lazy, deleted, methods


def _toml_str(value: str) -> str:
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'


def _toml_list(values: list[str]) -> str:
    if not values:
        return "[]"
    return "[\n" + "".join(f"    {_toml_str(v)},\n" for v in values) + "]"


def scan_host_attrs(root: Path) -> str:
    cls = _engine_class(root)
    ports, state, lazy, deleted, methods = _engine_members(cls)
    reads: dict[str, list[str]] = defaultdict(list)
    uses: dict[str, list[str]] = defaultdict(list)
    absent: dict[str, set[str]] = defaultdict(set)
    written: dict[str, list[str]] = defaultdict(list)
    for path in sorted((root / SCANNED).rglob("*.py")):
        tree = _parse(path)
        if tree is None:
            continue
        rel = path.relative_to(root).as_posix()
        parents = _parents(tree)
        constants = _str_constants(tree)
        for node in ast.walk(tree):
            if not (
                isinstance(node, ast.Call)
                and isinstance(node.func, ast.Name)
                and node.func.id in ("getattr", "setattr", "hasattr")
                and len(node.args) >= 2
                and _names_engine(node.args[0])
            ):
                continue
            name = _attr_name(node.args[1], constants)
            if name is None:
                continue
            if node.func.id == "setattr":
                written[name].append(f"{rel}:{node.lineno}")
                continue
            reads[name].append(f"{rel}:{node.lineno}")
            if node.func.id == "getattr":
                uses[name].extend(_uses(node, parents))
                absent[name].add(ast.unparse(node.args[2]) if len(node.args) > 2 else "AttributeError")
    seams: dict[str, list[str]] = defaultdict(list)
    for path in sorted((root / TESTS).rglob("*.py")):
        tree = _parse(path)
        if tree is None:
            continue
        rel = path.relative_to(root).as_posix()
        for node in ast.walk(tree):
            if isinstance(node, ast.Assign):
                for t in node.targets:
                    if isinstance(t, ast.Attribute) and _names_engine(t.value) and t.attr in methods:
                        seams[t.attr].append(f"{rel}:{node.lineno}")
            elif (
                isinstance(node, ast.Call)
                and ast.unparse(node.func).endswith("setattr")
                and len(node.args) >= 2
                and _names_engine(node.args[0])
                and isinstance(node.args[1], ast.Constant)
                and node.args[1].value in methods
            ):
                seams[node.args[1].value].append(f"{rel}:{node.lineno}")
    rows: list[tuple[str, str]] = []
    for name in sorted(set(reads) | set(written)):
        if name in ports:
            kind = "port"
        elif name in state:
            kind = "state"
        elif name in lazy:
            kind = "lazy"
        elif name in methods:
            kind = "seam"
        else:
            kind = "host"
        rows.append((name, kind))
    for name in sorted(seams):
        if name not in reads and name not in written:
            rows.append((name, "seam"))
    masked = [name for name, kind in rows if kind in MASKED_KINDS]
    if len(masked) > MASK_BITS:
        raise SystemExit(f"{len(masked)} masked names do not fit a {MASK_BITS}-bit mask")
    out = [
        "# What the engine's Python object answers for, read off the pin by",
        "# export/scripts/scan_host_attrs.py; do not edit (--write rewrites it).",
        "#",
        "# kind: host (only when the host set it), lazy (set outside __init__),",
        "# state (set in __init__), port (a constructor collaborator), seam (a method",
        "# the tests replace on an instance). `bit` is the name's bit in the engine's",
        "# host-attribute mask (host, lazy and seam names). `absent` is what the reader",
        "# takes when the attribute is missing (the getattr default as written);",
        "# `writes` are the setattr calls of the package that put it on the engine.",
        f'pin = "{pin()}"',
        "",
    ]
    for name, kind in rows:
        out.append("[[attr]]")
        out.append(f"name = {_toml_str(name)}")
        out.append(f"kind = {_toml_str(kind)}")
        if kind in MASKED_KINDS:
            out.append(f"bit = {masked.index(name)}")
        if name in deleted:
            out.append("deleted = true")
        out.append(f"absent = {_toml_list(sorted(absent.get(name, set())))}")
        out.append(f"reads = {_toml_list(reads.get(name, []))}")
        out.append(f"writes = {_toml_list(written.get(name, []))}")
        out.append(f"calls = {_toml_list(sorted(set(uses.get(name, []))))}")
        out.append(f"replaced_in = {_toml_list(seams.get(name, []))}")
        out.append("")
    return "\n".join(out)


def _query_aliases(tree: ast.Module) -> set[str]:
    """Local names a test binds to the module ``protocore.runtime.query``."""
    aliases: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for a in node.names:
                if a.name == QUERY_MODULE and a.asname:
                    aliases.add(a.asname)
        elif isinstance(node, ast.ImportFrom) and node.module == "protocore.runtime" and node.level == 0:
            for a in node.names:
                if a.name == "query":
                    aliases.add(a.asname or a.name)
    return aliases


def _kind(node: ast.stmt) -> tuple[str, str]:
    if isinstance(node, ast.ClassDef):
        return "class", ""
    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
        sig = f"({ast.unparse(node.args)})"
        if isinstance(node, ast.FunctionDef):
            return "function", sig
        gen = any(
            isinstance(n, (ast.Yield, ast.YieldFrom))
            for n in ast.walk(node)
            if _enclosing_def(node, n)
        )
        return ("asyncgen" if gen else "coroutine"), sig
    return "value", ""


def _enclosing_def(top: ast.AST, target: ast.AST) -> bool:
    """Whether ``target`` belongs to ``top`` itself and not to a nested def."""
    stack = list(ast.iter_child_nodes(top))
    while stack:
        n = stack.pop()
        if n is target:
            return True
        if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.ClassDef)):
            continue
        stack.extend(ast.iter_child_nodes(n))
    return False


def scan_query_private(root: Path) -> str:
    users: dict[str, set[str]] = defaultdict(set)
    for path in sorted((root / TESTS).rglob("*.py")):
        tree = _parse(path)
        if tree is None:
            continue
        rel = path.relative_to(root).as_posix()
        aliases = _query_aliases(tree)
        for node in ast.walk(tree):
            if isinstance(node, ast.ImportFrom) and node.module == QUERY_MODULE and node.level == 0:
                for a in node.names:
                    if a.name.startswith("_"):
                        users[a.name].add(rel)
            elif (
                isinstance(node, ast.Attribute)
                and isinstance(node.value, ast.Name)
                and node.value.id in aliases
                and node.attr.startswith("_")
                and not node.attr.startswith("__")
            ):
                users[node.attr].add(rel)
    module = _parse(root / "protocore" / "runtime" / "query.py")
    if module is None:
        raise SystemExit("protocore/runtime/query.py does not parse at the pin")
    defined: dict[str, tuple[str, str, int]] = {}
    for node in module.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            kind, sig = _kind(node)
            defined[node.name] = (kind, sig, node.lineno)
        elif isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            for t in targets:
                if isinstance(t, ast.Name):
                    defined[t.id] = ("value", "", node.lineno)
        elif isinstance(node, ast.ImportFrom):
            for a in node.names:
                defined[a.asname or a.name] = ("import", f"from {node.module} import {a.name}", node.lineno)
    out = [
        "# Private names of protocore.runtime.query the pin's tests reach, read off",
        "# the pin by export/scripts/scan_host_attrs.py; do not edit (--write rewrites it).",
        "#",
        "# kind: function | coroutine | asyncgen | class | value | import (re-exported),",
        "# `missing` when the module does not define the name (the test reaches a",
        "# name that is gone). `line` is the definition's line at the pin, `tests`",
        "# the number of test files that reach it.",
        f'pin = "{pin()}"',
        "",
    ]
    for name in sorted(users):
        kind, sig, line = defined.get(name, ("missing", "", 0))
        out.append("[[name]]")
        out.append(f"name = {_toml_str(name)}")
        out.append(f"kind = {_toml_str(kind)}")
        if sig:
            out.append(f"signature = {_toml_str(sig)}")
        out.append(f"line = {line}")
        out.append(f"tests = {len(users[name])}")
        out.append("")
    return "\n".join(out)


def _rows(root: Path) -> list[tuple[str, str]]:
    """``(name, kind)`` of host_attrs.toml, in table order."""
    import tomllib

    table = tomllib.loads(scan_host_attrs(root))
    return [(row["name"], row["kind"]) for row in table["attr"]]


def scan_pin_surface(root: Path) -> str:
    """The Rust side of the tables: the mask, the engine's members, the config's fields."""
    cls = _engine_class(root)
    ports, state, lazy, _deleted, methods = _engine_members(cls)
    members: set[str] = set(ports) | set(state) | set(lazy) | set(methods)
    for node in cls.body:
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            members |= {t.id for t in targets if isinstance(t, ast.Name)}
    rows = _rows(root)
    masked = [(n, k) for n, k in rows if k in MASKED_KINDS]
    tree = _parse(root / ENGINE_MODULE)
    assert tree is not None
    config = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == CONFIG_CLASS)
    fields = [
        n.target.id
        for n in config.body
        if isinstance(n, ast.AnnAssign) and isinstance(n.target, ast.Name)
        and not ast.unparse(n.annotation).startswith("ClassVar")
    ]
    out = [
        "// This Source Code Form is subject to the terms of the Mozilla Public",
        "// License, v. 2.0. If a copy of the MPL was not distributed with this",
        "// file, You can obtain one at https://mozilla.org/MPL/2.0/.",
        "",
        "//! What the pin's `QueryEngine` and `QueryEngineConfig` declare, read off",
        f"//! the pin ({pin()[:7]}) by export/scripts/scan_host_attrs.py; do not edit.",
        "",
        "/// Names of the engine's host-attribute mask, with their bit",
        "/// (export/surface/host_attrs.toml: kinds host, lazy and seam).",
        "pub(crate) const MASKED: &[(&str, u32)] = &[",
        *[f'    ("{n}", {i}),' for i, (n, _k) in enumerate(masked)],
        "];",
        "",
        "/// Names that exist on the engine only when the host put them there.",
        "pub(crate) const HOST_ONLY: &[&str] = &[",
        *[f'    "{n}",' for n, k in rows if k == "host"],
        "];",
        "",
        "/// Every member of the pin's `QueryEngine`: methods, properties, class",
        "/// attributes and the attributes its methods set on `self`.",
        "pub(crate) const PIN_MEMBERS: &[&str] = &[",
        *[f'    "{n}",' for n in sorted(members)],
        "];",
        "",
        "// The fields of `QueryEngineConfig`, in the pin's order.",
        "config_fields! {",
        *[f"    {i} {n} get_{n.lstrip('_')} set_{n.lstrip('_')};" for i, n in enumerate(fields)],
        "}",
        "",
    ]
    return "\n".join(out)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    root = pinned_tree()
    tables = {
        HOST_ATTRS: scan_host_attrs(root),
        QUERY_PRIVATE: scan_query_private(root),
        PIN_SURFACE: scan_pin_surface(root),
    }
    if args.write:
        for dest, text in tables.items():
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(text, encoding="utf-8")
            print(f"wrote {dest.relative_to(REPO_ROOT)}")
        return 0
    stale = [dest for dest, text in tables.items() if not dest.exists() or dest.read_text(encoding="utf-8") != text]
    for dest in stale:
        print(f"FAIL  {dest.relative_to(REPO_ROOT)} is not what the pin gives (--write)")
    if not stale:
        print("host_attrs.toml, query_private.toml and engine/pin_surface.rs are the pin's")
    return 1 if stale else 0


if __name__ == "__main__":
    sys.exit(main())
