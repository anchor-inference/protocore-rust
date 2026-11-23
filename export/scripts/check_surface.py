#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Check the facade of an installed wheel against the pinned upstream tree.

The upstream suite only reaches what its tests happen to import; these checks
walk the pin instead. They read the package an interpreter actually imports
(``--python``), not the source tree, unless ``--tree`` says otherwise.

    check_surface.py --kinds   [--python PY | --tree]
        Every module of the installed facade holds only what its kind in
        export/SOURCE_MAP.toml allows (the AST, statement by statement):
        native     imports and ``try`` import fallbacks the pin has, ``__all__``,
                   typing aliases copied from the pin, ``X = _Unbuilt("<module>.X")``
                   and ``from protocore._rs.<module> import X as X``;
        native-wrapper  as native, plus classes whose methods are one statement
                   that delegates (``return await self._rs_x(...)``);
        hybrid     as native, plus the pin's Protocol, ABC, exception and Enum
                   classes and its field-only dataclasses, each equal to the
                   pin's, and the functions export/facade/hybrid_allow.toml names;
        alias-only imports, ``__all__`` and typing aliases;
        barrel     imports and ``__all__``;
        shim, asset the pin's file, byte for byte (sha256);
        and no module of the package is outside the map but the hand-written ones.
    check_surface.py --surface [--python PY]
        Imports every module of the pin from the installed package: ``__all__``
        is the pin's letter for letter (type and order; absent where the pin
        has none), and every name the pin binds at top level is bound.
    check_surface.py --dataclasses [--python PY]
        Every dataclass of export/native_classes.toml that the extension builds
        is a dataclass with the pin's fields and parameters (``is_dataclass``,
        ``fields``, ``__dataclass_params__.frozen``, ``replace``).
    check_surface.py --modules PATTERN... [--python PY | --tree]
        Stand-ins per module (``contracts.*``, ``runtime.query``); exit 1 while
        any is left.
    check_surface.py --mypy [--python PY]
        ``mypy --strict`` on a file that imports every public name of the pin
        from the installed package, typed through the package's stubs.
    check_surface.py --classes [--write]
        export/native_classes.toml is the table of the pin's dataclasses.

Exit code is non-zero when anything does not hold.
"""
from __future__ import annotations

import argparse
import ast
import dataclasses
import hashlib
import importlib
import os
import re
import subprocess
import sys
import tomllib
from fnmatch import fnmatchcase
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _upstream import pinned_tree  # noqa: E402
from gen_facade import (  # noqa: E402
    FACADE,
    Classifier,
    Module,
    dataclass_methods,
    dotted,
    installed_package,
    is_alias,
    is_dataclass_node,
    is_hand_written,
    load_modules,
    load_overrides,
)

SOURCE_MAP = REPO_ROOT / "export" / "SOURCE_MAP.toml"
NATIVE_CLASSES = REPO_ROOT / "export" / "native_classes.toml"
HYBRID_ALLOW = REPO_ROOT / "export" / "facade" / "hybrid_allow.toml"
MYPY_DIR = REPO_ROOT / "target" / "facade-mypy"

# The dataclasses whose identity the turn depends on (object.__setattr__ on
# the engine's config, the run-scoped state the engine hands out): never
# copied into the facade.
NATIVE_REQUIRED = frozenset({
    "protocore.runtime.query_engine.QueryEngineConfig",
    "protocore.contracts.run_state.RunScopedState",
})
DATACLASS_PARAMS = ("init", "repr", "eq", "order", "unsafe_hash", "frozen", "match_args", "kw_only", "slots")

NATIVE_KINDS = ("native",)
# The facade module of a module whose translation is generated is rendered
# like any other; the generator gives it its kind by what it holds.
FACADE_KIND = {"generated": "hybrid"}
_UNBUILT_IMPORT = "from protocore._rs import _Unbuilt"


# --- the pin ------------------------------------------------------------------

def pin_all(mod: Module) -> list[str] | tuple[str, ...] | None:
    """The pin's ``__all__`` of a module, as written (a list or a tuple), or None."""
    value = None
    for node in mod.tree.body:
        targets = node.targets if isinstance(node, ast.Assign) else [node.target] if isinstance(node, ast.AnnAssign) else []
        if any(isinstance(t, ast.Name) and t.id == "__all__" for t in targets) and node.value is not None:
            value = ast.literal_eval(node.value)
    return value


def _bound(body: list[ast.stmt]) -> set[str]:
    names: set[str] = set()
    for node in body:
        if isinstance(node, (ast.Import, ast.ImportFrom)):
            for alias in node.names:
                if alias.name != "*":
                    names.add(alias.asname or alias.name.split(".")[0])
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            names.add(node.name)
        elif isinstance(node, ast.TypeAlias):
            names.add(node.name.id)
        elif isinstance(node, (ast.Assign, ast.AnnAssign)):
            if isinstance(node, ast.AnnAssign) and node.value is None:
                continue
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            for target in targets:
                names.update(n.id for n in ast.walk(target) if isinstance(n, ast.Name))
        elif isinstance(node, ast.Try):
            names |= _bound(node.body)
            for handler in node.handlers:
                names |= _bound(handler.body)
            names |= _bound(node.orelse) | _bound(node.finalbody)
    return names


def pin_bound(mod: Module) -> set[str]:
    """Every name the pin's module binds by being imported (TYPE_CHECKING blocks aside), ``__all__`` aside."""
    return _bound(mod.tree.body) - {"__all__"}


def _annotation_head(annotation: ast.expr) -> str:
    core = annotation.value if isinstance(annotation, ast.Subscript) else annotation
    return ast.unparse(core).split(".")[-1]


def dataclass_fields(node: ast.ClassDef) -> list[str]:
    """Field names ``dataclasses.fields`` gives for a class of the pin, in order."""
    found: list[str] = []
    for stmt in node.body:
        if not (isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name)):
            continue
        head = _annotation_head(stmt.annotation)
        if head in ("ClassVar", "InitVar", "KW_ONLY"):
            continue
        if isinstance(stmt.annotation, ast.Constant) and isinstance(stmt.annotation.value, str):
            if re.match(r"^(typing\.|dataclasses\.)?(ClassVar|InitVar|KW_ONLY)\b", stmt.annotation.value):
                continue
        found.append(stmt.target.id)
    return found


def dataclass_params(node: ast.ClassDef) -> dict[str, bool]:
    """The keyword parameters the pin passes to ``@dataclass``, as written."""
    for dec in node.decorator_list:
        if isinstance(dec, ast.Call) and ast.unparse(dec.func).split(".")[-1] == "dataclass":
            return {kw.arg: ast.literal_eval(kw.value) for kw in dec.keywords if kw.arg in DATACLASS_PARAMS}
    return {}


def _defaulted(node: ast.ClassDef) -> dict[str, bool]:
    """Whether each field of the pin has a default (a value or ``field(default...)``)."""
    out: dict[str, bool] = {}
    for stmt in node.body:
        if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
            value = stmt.value
            if value is None:
                out[stmt.target.id] = False
            elif isinstance(value, ast.Call) and ast.unparse(value.func).split(".")[-1] == "field":
                keys = {kw.arg for kw in value.keywords}
                out[stmt.target.id] = bool(keys & {"default", "default_factory"}) or "init" in keys
            else:
                out[stmt.target.id] = True
    return out


def pin_dataclasses(modules: dict[str, Module], *, exported_only: bool = True) -> list[dict]:
    """Every ``@dataclass`` the pin names in a module's ``__all__``, in module order
    (with ``exported_only=False``, every module-level ``@dataclass`` of the pin)."""
    table: list[dict] = []
    for path in sorted(modules):
        mod = modules[path]
        exported = set(pin_all(mod) or ())
        for node in mod.tree.body:
            if isinstance(node, ast.ClassDef) and is_dataclass_node(node) \
                    and (node.name in exported or not exported_only):
                table.append({
                    "name": f"{dotted(path)}.{node.name}",
                    "frozen": bool(dataclass_params(node).get("frozen", False)),
                    "fields": dataclass_fields(node),
                    "field_only": not dataclass_methods(node),
                })
    return table


# --- the package checked -------------------------------------------------------

def package_dir(args: argparse.Namespace) -> Path:
    if args.tree:
        return FACADE
    if args.python:
        return installed_package(args.python)
    return installed_package(sys.executable)


def module_file(base: Path, path: str) -> Path:
    return base / (path + ".py")


def source_map() -> list[dict]:
    return tomllib.loads(SOURCE_MAP.read_text(encoding="utf-8"))["files"]


def hybrid_allowed() -> set[str]:
    if not HYBRID_ALLOW.exists():
        return set()
    data = tomllib.loads(HYBRID_ALLOW.read_text(encoding="utf-8"))
    for entry in data.get("function", []):
        if not " ".join(str(entry.get("reason", "")).split()):
            raise SystemExit(f"{HYBRID_ALLOW}: {entry} gives no reason")
    return {entry["name"] for entry in data.get("function", [])}


def _is_delegating(fn: ast.FunctionDef | ast.AsyncFunctionDef) -> bool:
    """One statement that hands the call to a method of the native base."""
    body = list(fn.body)
    if body and isinstance(body[0], ast.Expr) and isinstance(body[0].value, ast.Constant) \
            and isinstance(body[0].value.value, str):
        body = body[1:]
    if len(body) != 1:
        return False
    stmt = body[0]

    def call(expr: ast.expr | None) -> bool:
        if isinstance(expr, ast.Await):
            expr = expr.value
        return isinstance(expr, ast.Call) and all(
            not isinstance(n, (ast.Lambda, ast.ListComp, ast.DictComp, ast.SetComp, ast.GeneratorExp, ast.IfExp))
            for n in ast.walk(expr)
        )

    if isinstance(stmt, ast.Return):
        return call(stmt.value)
    if isinstance(stmt, ast.Expr):
        return call(stmt.value)
    if isinstance(stmt, ast.AsyncFor) and not stmt.orelse and len(stmt.body) == 1:
        inner = stmt.body[0]
        return (call(stmt.iter) and isinstance(inner, ast.Expr) and isinstance(inner.value, ast.Yield)
                and isinstance(inner.value.value, ast.Name) and isinstance(stmt.target, ast.Name)
                and inner.value.value.id == stmt.target.id)
    return False


def kind_problems(path: str, kind: str, text: str, mod: Module, classifier: Classifier,
                  allowed_functions: set[str]) -> list[str]:
    """What the facade module ``path`` holds that its kind does not allow."""
    qual = dotted(path)
    namespace = "protocore._rs" + ("" if qual == "protocore" else qual[len("protocore"):])
    try:
        tree = ast.parse(text)
    except SyntaxError as exc:
        return [f"{qual}: does not parse: {exc}"]
    pin_stmts = {ast.dump(n) for n in mod.tree.body}
    pin_classes = mod.classes
    bound = pin_bound(mod)
    problems: list[str] = []
    body = list(tree.body)
    pin_doc = ast.get_docstring(mod.tree, clean=False)
    if body and isinstance(body[0], ast.Expr) and isinstance(body[0].value, ast.Constant) \
            and isinstance(body[0].value.value, str):
        if body[0].value.value != pin_doc:
            problems.append(f"{qual}: the module docstring is not the pin's")
        body = body[1:]
    native_like = kind in NATIVE_KINDS or kind in ("hybrid", "native-wrapper")
    for node in body:
        line = f"{qual}:{node.lineno}"
        dumped = ast.dump(node)
        if isinstance(node, ast.ImportFrom) and node.module == "__future__":
            continue
        if isinstance(node, (ast.Import, ast.ImportFrom, ast.Try)):
            if dumped in pin_stmts:
                continue
            if native_like and ast.unparse(node) == _UNBUILT_IMPORT:
                continue
            if native_like and isinstance(node, ast.ImportFrom) and node.module == namespace and node.level == 0 \
                    and all(a.asname == a.name and a.name in bound for a in node.names):
                continue
            problems.append(f"{line}: an import the pin does not have: {ast.unparse(node)[:120]}")
            continue
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            names = [t.id for t in targets if isinstance(t, ast.Name)]
            if names == ["__all__"]:
                if dumped not in pin_stmts:
                    problems.append(f"{line}: __all__ is not the pin's statement")
                continue
            if native_like and isinstance(node, ast.Assign) and len(names) == 1 and len(node.targets) == 1 \
                    and isinstance(node.value, ast.Call) and ast.unparse(node.value.func) == "_Unbuilt":
                want = f"{qual}.{names[0]}"
                args = node.value.args
                if names[0] in bound and not node.value.keywords and len(args) == 1 \
                        and isinstance(args[0], ast.Constant) and args[0].value == want:
                    continue
                problems.append(f"{line}: a stand-in for {names[0]} that is not _Unbuilt({want!r})")
                continue
            if kind != "barrel" and dumped in pin_stmts and len(names) == 1 and is_alias(mod, node.value):
                continue
            problems.append(f"{line}: an assignment its kind does not allow: {ast.unparse(node)[:120]}")
            continue
        if isinstance(node, ast.TypeAlias):
            if kind != "barrel" and dumped in pin_stmts:
                continue
            problems.append(f"{line}: a type alias the pin does not have")
            continue
        if isinstance(node, ast.ClassDef):
            pin_node = pin_classes.get(node.name)
            if kind == "hybrid" and pin_node is not None and ast.dump(pin_node) == dumped:
                if classifier.kind(mod.path, node.name):
                    continue
                if is_dataclass_node(pin_node) and not dataclass_methods(pin_node):
                    continue
                problems.append(f"{line}: class {node.name} is copied from the pin but is neither a "
                                "Protocol/ABC/exception/Enum nor a field-only dataclass")
                continue
            if kind == "native-wrapper" and node.bases:
                bad = [s.name for s in node.body if isinstance(s, (ast.FunctionDef, ast.AsyncFunctionDef))
                       and not _is_delegating(s)]
                others = [type(s).__name__ for s in node.body
                          if not isinstance(s, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Pass))
                          and not (isinstance(s, ast.Expr) and isinstance(s.value, ast.Constant))]
                if not bad and not others:
                    continue
                problems.append(f"{line}: class {node.name}: not one delegating statement: {', '.join(bad + others)}")
                continue
            problems.append(f"{line}: class {node.name}: its kind ({kind}) does not allow a class "
                            + ("that differs from the pin's" if pin_node is not None else "the pin does not have"))
            continue
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            pin_fn = next((n for n in mod.tree.body if isinstance(n, type(node)) and n.name == node.name), None)
            if kind == "hybrid" and f"{qual}.{node.name}" in allowed_functions and pin_fn is not None \
                    and ast.dump(pin_fn) == dumped:
                continue
            problems.append(f"{line}: function {node.name}: logic in the facade "
                            f"(not in {HYBRID_ALLOW.relative_to(REPO_ROOT)} or not the pin's)")
            continue
        problems.append(f"{line}: a top-level {type(node).__name__} its kind does not allow")
    return problems


def check_kinds(base: Path, root: Path) -> int:
    modules = load_modules(root)
    classifier = Classifier(modules, set(load_overrides()))
    allowed_functions = hybrid_allowed()
    problems: list[str] = []
    counts: dict[str, int] = {}
    mapped: set[str] = set()
    for entry in source_map():
        rel = entry["src"][len("protocore/"):]
        mapped.add(rel)
        kind = entry["kind"]
        counts[kind] = counts.get(kind, 0) + 1
        file = base / rel
        if not file.is_file():
            problems.append(f"{rel}: missing from {base}")
            continue
        if kind in ("shim", "asset"):
            want = hashlib.sha256((root / entry["src"]).read_bytes()).hexdigest()
            have = hashlib.sha256(file.read_bytes()).hexdigest()
            if want != have:
                problems.append(f"{rel}: {kind} differs from the pin (sha256 {have[:12]}, pin {want[:12]})")
            continue
        path = rel[:-3]
        problems += kind_problems(path, FACADE_KIND.get(kind, kind), file.read_text(encoding="utf-8"), modules[path], classifier,
                                  allowed_functions)
    for file in sorted(base.rglob("*")):
        if not file.is_file() or "__pycache__" in file.parts:
            continue
        rel = file.relative_to(base)
        if rel.as_posix() in mapped or is_hand_written(rel):
            continue
        if len(rel.parts) == 1 and rel.name.startswith("_rs.") and rel.suffix in (".so", ".pyd"):
            continue
        problems.append(f"{rel.as_posix()}: in the package, but neither in {SOURCE_MAP.name} nor hand-written")
    for line in problems:
        print(f"FAIL  {line}")
    print(f"kinds of {base}: {sum(counts.values())} files ({', '.join(f'{k}={v}' for k, v in sorted(counts.items()))}), "
          f"{len(problems)} problems")
    return 1 if problems else 0


def check_surface(root: Path) -> int:
    modules = load_modules(root)
    from protocore._rs import _Unbuilt  # the interpreter's own package

    package = Path(importlib.import_module("protocore").__file__).resolve().parent
    if package == FACADE.resolve():
        raise SystemExit(f"protocore is imported from the source tree {package}, not from an installed wheel")
    problems: list[str] = []
    stubs = 0
    for path in sorted(modules):
        qual = dotted(path)
        try:
            module = importlib.import_module(qual)
        except Exception as exc:  # noqa: BLE001 - every failure is reported
            problems.append(f"{qual}: does not import: {type(exc).__name__}: {exc}")
            continue
        want = pin_all(modules[path])
        have = module.__dict__.get("__all__")
        if want is None and have is not None:
            problems.append(f"{qual}: has __all__, the pin has none")
        elif want is not None and (type(have) is not type(want) or list(have) != list(want)):
            problems.append(f"{qual}: __all__ is not the pin's ({type(have).__name__} of "
                            f"{len(have) if have is not None else 0}, pin {type(want).__name__} of {len(want)})")
        for name in sorted(pin_bound(modules[path])):
            if name not in module.__dict__:
                problems.append(f"{qual}.{name}: bound by the pin, missing here")
            elif isinstance(module.__dict__[name], _Unbuilt):
                stubs += 1
    for line in problems:
        print(f"FAIL  {line}")
    print(f"surface of {package}: {len(modules)} modules, {stubs} names bound to a stand-in; {len(problems)} problems")
    return 1 if problems else 0


def built_dataclasses(root: Path, *, exported_only: bool = True) -> tuple[dict[str, Module], list[tuple[dict, object | None]]]:
    """Every dataclass of the pin's table with what the installed package binds for it (None: a stand-in
    or not there). ``exported_only=False`` takes every module-level dataclass of the pin, not only
    the ones its ``__all__`` names."""
    from protocore._rs import _Unbuilt

    modules = load_modules(root)
    out: list[tuple[dict, object | None]] = []
    for entry in pin_dataclasses(modules, exported_only=exported_only):
        module_name, _, attr = entry["name"].rpartition(".")
        obj = getattr(importlib.import_module(module_name), attr, None)
        out.append((entry, None if obj is None or isinstance(obj, _Unbuilt) else obj))
    return modules, out


def check_dataclasses(root: Path) -> int:
    modules, table = built_dataclasses(root)
    problems: list[str] = []
    built = 0
    for entry, obj in table:
        if obj is None:
            continue
        built += 1
        found = dataclass_problems(entry["name"], obj, modules, entry)
        problems += found
        print(f"{'FAIL' if found else 'ok'}    {entry['name']}")
    for line in problems:
        print(f"FAIL  {line}")
    print(f"dataclasses of the pin: {len(table)}, {built} built and checked, {len(table) - built} stand-ins; "
          f"{len(problems)} problems")
    return 1 if problems else 0


def not_a_dataclass(name: str) -> str:
    """The one problem of a class bound natively before the dataclass emulation exists."""
    return f"{name}: not a dataclass (dataclasses.is_dataclass is false)"


def dataclass_problems(name: str, obj: object, modules: dict[str, Module], entry: dict) -> list[str]:
    """``is_dataclass``, ``fields``, ``__dataclass_params__``, ``__match_args__``, frozen assignment and
    ``replace`` as the pin has them. Every check runs: a class that is not a dataclass still has its
    match arguments and its frozen assignment compared, so the list says everything that differs."""
    problems: list[str] = []
    is_dc = dataclasses.is_dataclass(obj)
    if not is_dc:
        problems.append(not_a_dataclass(name))
    else:
        have = [f.name for f in dataclasses.fields(obj)]
        if have != entry["fields"]:
            problems.append(f"{name}: fields {have}, the pin has {entry['fields']}")
        params = getattr(obj, "__dataclass_params__", None)
        if params is None or bool(params.frozen) != entry["frozen"]:
            problems.append(f"{name}: frozen={getattr(params, 'frozen', None)}, the pin has frozen={entry['frozen']}")
    path = name.rpartition(".")[0][len("protocore."):].replace(".", "/")
    mod = modules.get(path) or modules.get(path + "/__init__")
    node = mod.classes[name.rpartition(".")[2]] if mod else None
    declared = dataclass_params(node) if node is not None else {}
    if node is not None and declared.get("match_args", True) and not declared.get("kw_only", False):
        match_args = list(getattr(obj, "__match_args__", ()))
        init_fields = [f for f in entry["fields"] if _init_field(node, f)]
        if match_args != init_fields:
            problems.append(f"{name}: __match_args__ {match_args}, the pin has {init_fields}")
    if node is not None and entry["fields"] and all(_defaulted(node).get(f, False) for f in entry["fields"]):
        try:
            instance = obj()  # type: ignore[operator]
        except Exception as exc:  # noqa: BLE001
            problems.append(f"{name}: the default instance raises {type(exc).__name__}: {exc}")
        else:
            first = entry["fields"][0]
            problems += _frozen_problems(name, instance, first, entry["frozen"])
            if is_dc:
                try:
                    copy = dataclasses.replace(instance, **{first: getattr(instance, first)})
                    if type(copy) is not type(instance) or copy != instance:
                        problems.append(f"{name}: replace() of a default instance is not an equal instance of the class")
                except Exception as exc:  # noqa: BLE001
                    problems.append(f"{name}: replace() of a default instance raises {type(exc).__name__}: {exc}")
    return problems


def _init_field(node: ast.ClassDef, name: str) -> bool:
    """Whether the pin's field ``name`` is an ``__init__`` parameter (``field(init=False)`` is not)."""
    for stmt in node.body:
        if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name) and stmt.target.id == name:
            call = stmt.value
            if isinstance(call, ast.Call) and ast.unparse(call.func) in ("field", "dataclasses.field"):
                for kw in call.keywords:
                    if kw.arg == "init" and isinstance(kw.value, ast.Constant):
                        return bool(kw.value.value)
            return True
    return True


def _frozen_problems(name: str, instance: object, first: str, frozen: bool) -> list[str]:
    """Assigning a field of a frozen dataclass raises ``FrozenInstanceError``; of another, it works."""
    try:
        setattr(instance, first, getattr(instance, first))
    except dataclasses.FrozenInstanceError:
        return [] if frozen else [f"{name}: assigning {first!r} raises FrozenInstanceError, the pin's class is not frozen"]
    except Exception as exc:  # noqa: BLE001
        return [f"{name}: assigning {first!r} raises {type(exc).__name__}: {exc}"]
    return [f"{name}: assigning {first!r} works, the pin's class is frozen"] if frozen else []


def check_modules(base: Path, patterns: list[str], root: Path) -> int:
    modules = load_modules(root)
    selected = [p for p in sorted(modules)
                if any(fnmatchcase(dotted(p)[len("protocore."):] if p != "__init__" else "", pat.removeprefix("protocore."))
                       or fnmatchcase(dotted(p), pat) for pat in patterns)]
    if not selected:
        raise SystemExit(f"no module of the pin matches {patterns}")
    total = 0
    for path in selected:
        file = module_file(base, path)
        count = 0
        if file.is_file():
            for node in ast.parse(file.read_text(encoding="utf-8")).body:
                if isinstance(node, ast.Assign) and isinstance(node.value, ast.Call) \
                        and ast.unparse(node.value.func) == "_Unbuilt":
                    count += 1
        total += count
        print(f"{count:6d}  {dotted(path)}")
    print(f"stand-ins in {len(selected)} modules of {base}: {total}")
    return 1 if total else 0


def check_mypy(root: Path) -> int:
    modules = load_modules(root)
    lines = ["# Imports every public name of the pin from the installed package.", "from __future__ import annotations"]
    count = 0
    for i, path in enumerate(sorted(modules)):
        mod = modules[path]
        exported = pin_all(mod)
        if exported is None:
            exported = sorted(
                n for n in _bound([s for s in mod.tree.body if not isinstance(s, (ast.Import, ast.ImportFrom, ast.Try))])
                if not n.startswith("_")
            )
        for j, name in enumerate(exported):
            lines.append(f"from {dotted(path)} import {name} as _n{i}_{j}")
            count += 1
    MYPY_DIR.mkdir(parents=True, exist_ok=True)
    probe = MYPY_DIR / "import_every_name.py"
    probe.write_text("\n".join(lines) + "\n", encoding="utf-8")
    out = subprocess.run([sys.executable, "-m", "mypy", "--strict", "--no-incremental", "--cache-dir", os.devnull,
                          str(probe)], capture_output=True, text=True, cwd=str(MYPY_DIR))
    print(out.stdout.strip())
    if out.stderr.strip():
        print(out.stderr.strip())
    print(f"mypy --strict on {count} imported names: exit {out.returncode}")
    return 0 if out.returncode == 0 else 1


def render_classes(modules: dict[str, Module]) -> str:
    table = pin_dataclasses(modules)
    out = [
        "# The dataclasses the pin names in a module's __all__ - written by",
        "# export/scripts/check_surface.py --classes --write; checked by --classes.",
        "#",
        "# Policy. Every one of them is `dataclass-native` - the extension builds it",
        "# as a class with the pin's `__dataclass_fields__` (real `dataclasses.Field`",
        "# objects, in the pin's order), `__dataclass_params__`, `__match_args__`,",
        "# `__init__` over the init fields, dataclass `__eq__`/`__hash__`/`__repr__`,",
        "# `FrozenInstanceError` from `__setattr__` when frozen, `object.__setattr__`",
        "# through the field's descriptor, and `__dict__` as a snapshot of the",
        "# fields - unless the area that owns its module lists it under",
        "# `dataclass_python` in its own export/facade/native.d/<area>.toml. Then the",
        "# facade copies the pin's class verbatim (`dataclass-python`), which only a",
        "# carrier of the host's data that the turn never reads may be, and only",
        "# when its body declares fields and nothing else (`field_only`); the",
        "# generator refuses anything else, and anything marked `native_required`.",
        "# The third case is a class of a module the facade keeps as the pin's own",
        "# file (`pin_python_modules` in an area's native.d): it is neither built",
        "# nor copied, the pin's module defines it as it is.",
        "# check_surface.py --surface compares every built one with this table:",
        "# is_dataclass, the field names in order, frozen, and replace() of a",
        "# default instance.",
        "#",
        f"# {len(table)} classes, {sum(e['frozen'] for e in table)} frozen, "
        f"{sum(e['field_only'] for e in table)} field-only.",
    ]
    for entry in table:
        out += [
            "",
            "[[class]]",
            f'name = "{entry["name"]}"',
            f"frozen = {'true' if entry['frozen'] else 'false'}",
            "fields = [" + ", ".join(f'"{f}"' for f in entry["fields"]) + "]",
            f"field_only = {'true' if entry['field_only'] else 'false'}",
        ]
        if entry["name"] in NATIVE_REQUIRED:
            out.append("native_required = true")
    return "\n".join(out) + "\n"


def check_classes(root: Path, write: bool) -> int:
    modules = load_modules(root)
    missing = NATIVE_REQUIRED - {e["name"] for e in pin_dataclasses(modules)}
    if missing:
        raise SystemExit(f"native_required names no dataclass of the pin's __all__: {sorted(missing)}")
    text = render_classes(modules)
    if write:
        NATIVE_CLASSES.write_text(text, encoding="utf-8")
        print(f"wrote {NATIVE_CLASSES.relative_to(REPO_ROOT)}")
        return 0
    have = NATIVE_CLASSES.read_text(encoding="utf-8") if NATIVE_CLASSES.exists() else ""
    if have != text:
        print(f"FAIL  {NATIVE_CLASSES.relative_to(REPO_ROOT)} is not the pin's table; run check_surface.py --classes --write")
        return 1
    count = text.count("[[class]]")
    print(f"ok    {NATIVE_CLASSES.relative_to(REPO_ROOT)}: {count} dataclasses of the pin")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--kinds", action="store_true")
    mode.add_argument("--surface", action="store_true")
    mode.add_argument("--modules", nargs="+", metavar="PATTERN")
    mode.add_argument("--dataclasses", action="store_true")
    mode.add_argument("--mypy", action="store_true")
    mode.add_argument("--classes", action="store_true")
    where = parser.add_mutually_exclusive_group()
    where.add_argument("--python", help="the interpreter whose installed package is checked")
    where.add_argument("--tree", action="store_true", help="check python/protocore instead of an installed package")
    parser.add_argument("--write", action="store_true", help="with --classes: rewrite the table")
    parser.add_argument("--upstream", type=Path, default=None,
                        help="the pinned tree to read (default: export/scripts/_upstream.pinned_tree())")
    args = parser.parse_args()
    if args.write and not args.classes:
        parser.error("--write goes with --classes")
    imports = args.surface or args.dataclasses or args.mypy
    if imports and args.tree:
        parser.error("--surface, --dataclasses and --mypy import the installed package; --tree does not apply")
    if imports and args.python and Path(args.python).absolute() != Path(sys.executable).absolute():
        # Run in the interpreter whose package is checked.
        argv, skip = [], False
        for arg in sys.argv[1:]:
            if skip or arg.startswith("--python="):
                skip = False
                continue
            if arg == "--python":
                skip = True
                continue
            argv.append(arg)
        os.execv(args.python, [args.python, "-P", str(Path(__file__).resolve()), *argv])
    root = args.upstream.resolve() if args.upstream else pinned_tree()
    if args.classes:
        return check_classes(root, args.write)
    if args.surface:
        return check_surface(root)
    if args.dataclasses:
        return check_dataclasses(root)
    if args.mypy:
        return check_mypy(root)
    base = package_dir(args)
    if args.kinds:
        return check_kinds(base, root)
    return check_modules(base, args.modules, root)


if __name__ == "__main__":
    raise SystemExit(main())
