#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Generate the Python facade ``python/protocore`` from the pinned upstream tree.

Every module of the pin gets a module of the same path, with the same
``__all__`` and the same top-level names, private ones included, in the
order the pin binds them:

* imports and the import fallbacks of a ``try`` are kept as they are, so a
  name another module or a test imports from here is where the pin has it;
* a class the pin declares as a ``Protocol``, an ``ABC``, an exception or an
  ``Enum`` is copied verbatim - it is a declaration, not logic;
* a typing alias (``Literal[...]``, unions, generic aliases, ``TypeVar``, a
  ``type`` statement, a plain rebinding of another name) is copied verbatim;
* every other name - function, model, dataclass, constant, object - comes
  from the extension once the extension exports it: from the extension's
  namespace of the same module, ``from protocore._rs.<module> import X``
  (``protocore._rs`` itself for the package root), so two modules may bind
  the same short name; until then ``X = _Unbuilt("protocore.<module>.X")``, a
  stand-in that imports and raises ``protocore._rs.UnbuiltError`` on use;
  which names the extension exports is read from the fragments in
  ``export/facade/native.d/<area>.toml`` (:func:`load_native_names`), one per
  area, so an area that builds a name edits its own fragment and nothing else;
* a ``@dataclass`` of the pin is a name like any other (``dataclass-native``:
  the extension builds it); a fragment may instead list it under
  ``dataclass_python``, and the facade then copies the class verbatim
  (``dataclass-python``: a carrier of the host's data the turn never reads).
  Only a class whose body declares fields and nothing else qualifies - a
  method would be logic left in Python - and a class
  ``export/native_classes.toml`` marks ``native_required`` never does;
* ``if TYPE_CHECKING:`` blocks and module-level statements that only act
  (``registry.register(...)``) are left out.

Modules the crate does not translate (:data:`SHIM_PREFIXES`,
:data:`SHIM_MODULES`) are copied byte for byte, and so is the package data.
A module an area's fragment lists under ``pin_modules`` is copied byte for
byte as well (kind ``shim``), although the crate translates it: a host reads
that file on its own, outside the package, so the facade keeps the pin's
file, which imports nothing of the package, and the area checks its
translation against it (:func:`load_pin_modules`); so is a module listed
under ``pin_python_modules``, whose classes a host subclasses.
``export/facade/overrides.toml`` names declarations that would otherwise be
copied but cannot be at import time, each with its reason.

Three paths of the package are not generated and not compared here, because
they are not a translation of a module of the pin: ``_native.py`` (the
accelerator the pin imports when it is installed; its interface is the
pin's ``_native.pyi``), ``native/`` (the entry points of the native turn) and
``_rs/`` (the type stubs of the extension: a stub package, ``_rs/__init__.pyi``,
beside the compiled ``_rs`` module, which an import still finds first).
Their owners write them by hand; ``--write`` leaves them alone and
``--check`` lists them as owned elsewhere. The gate's wheel checks import
them from the installed package.

The kind of each module (see :func:`module_kind`) is what
``gen_source_map.py`` freezes in ``export/SOURCE_MAP.toml``.

The generator itself is frozen: a module is a function of the pin and of the
names of its own area's fragment only (:func:`render` reads nothing else that
an area edits), so two areas that regenerate their own modules never touch
the same file, and the merge of their branches is clean and passes
``--check``. A change to this script or to ``overrides.toml`` re-renders
modules of every area, so it does not travel on an area's branch: ``--check``
compares the sha256 of both with ``export/facade/FROZEN`` (the facade area's,
like the generator), and such a change lands on its own, together with a
full ``--write`` and the new stamp.

    gen_facade.py --write   # regenerate python/protocore
    gen_facade.py --check   # fail when python/protocore is not what the pin gives
    gen_facade.py --check --installed PYTHON
                            # ... the package that interpreter imports instead
    gen_facade.py --stubs   # stand-ins per module, for the gate's block
"""
from __future__ import annotations

import argparse
import ast
import builtins
import enum
import importlib
import json
import os
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _owners import load as load_owners  # noqa: E402
from _upstream import pin, pinned_tree  # noqa: E402

FACADE = REPO_ROOT / "python" / "protocore"
OVERRIDES = REPO_ROOT / "export" / "facade" / "overrides.toml"
FROZEN = REPO_ROOT / "export" / "facade" / "FROZEN"
NATIVE_FRAGMENTS = REPO_ROOT / "export" / "facade" / "native.d"
NATIVE_CLASSES = REPO_ROOT / "export" / "native_classes.toml"
# Paths of the package (relative to python/protocore) that are written by
# hand: neither generated nor compared by this script.
HAND_WRITTEN_FILES = frozenset({Path("_native.py")})
HAND_WRITTEN_DIRS = (Path("native"), Path("_rs"))

SHIM_PREFIXES = ("providers/openai_compat/", "mcp/", "conformance/")
# runtime/token_counting is the pin's file as it is: the pin itself imports
# the native estimator from protocore._native and keeps its own Python
# estimator as the specification the native one is compared with.
SHIM_MODULES = frozenset({"tools/decorator", "logging_utils", "testing", "runtime/token_counting"})
# Package data copied from the pin as it is.
DATA_GLOBS = ("py.typed", "_native.pyi", "prompts/templates/*.j2", "runtime/tool_retrieval_lexicon.json")

HEADER = (
    "# This Source Code Form is subject to the terms of the Mozilla Public\n"
    "# License, v. 2.0. If a copy of the MPL was not distributed with this\n"
    "# file, You can obtain one at https://mozilla.org/MPL/2.0/.\n"
    "#\n"
    "# Generated by export/scripts/gen_facade.py from protocore/{source} at {short};\n"
    "# do not edit.\n"
)

_BUILTIN_EXCEPTIONS = {
    name for name, obj in vars(builtins).items() if isinstance(obj, type) and issubclass(obj, BaseException)
}
_TYPEVAR_CALLS = {"TypeVar", "ParamSpec", "TypeVarTuple", "NewType"}


def is_shim(mod: str) -> bool:
    return mod in SHIM_MODULES or mod.startswith(SHIM_PREFIXES)


def is_hand_written(rel: Path) -> bool:
    """Whether a path of the package is written by hand rather than generated."""
    return rel in HAND_WRITTEN_FILES or any(rel.is_relative_to(d) for d in HAND_WRITTEN_DIRS)


def dotted(mod: str) -> str:
    """protocore dotted name of a module path (``runtime/query`` -> ``protocore.runtime.query``)."""
    if mod == "__init__":
        return "protocore"
    if mod.endswith("/__init__"):
        mod = mod[: -len("/__init__")]
    return "protocore." + mod.replace("/", ".")


def module_path(name: str) -> str | None:
    """Module path of a dotted ``protocore`` name, or None outside the package."""
    if name == "protocore":
        return "__init__"
    if not name.startswith("protocore."):
        return None
    return name[len("protocore."):].replace(".", "/")


@dataclass
class Module:
    path: str  # e.g. runtime/query, contracts/__init__
    tree: ast.Module
    source: str
    # local name -> (module path, name) for names imported from the package
    imported: dict[str, tuple[str, str]] = field(default_factory=dict)
    # local names imported from outside the package -> "module.attr"
    external: dict[str, str] = field(default_factory=dict)
    classes: dict[str, ast.ClassDef] = field(default_factory=dict)


def _type_checking(node: ast.stmt) -> bool:
    return isinstance(node, ast.If) and ast.unparse(node.test) in ("TYPE_CHECKING", "typing.TYPE_CHECKING")


def load_modules(root: Path) -> dict[str, Module]:
    modules: dict[str, Module] = {}
    for file in sorted((root / "protocore").rglob("*.py")):
        rel = file.relative_to(root / "protocore").as_posix()[:-3]
        source = file.read_text(encoding="utf-8")
        mod = Module(rel, ast.parse(source), source)
        package = dotted(rel) if rel.endswith("__init__") else dotted(rel).rsplit(".", 1)[0]
        for node in mod.tree.body:
            if isinstance(node, ast.ImportFrom):
                base = node.module or ""
                if node.level:
                    parts = package.split(".")
                    base = ".".join(parts[: len(parts) - node.level + 1] + ([base] if base else []))
                src = module_path(base)
                for alias in node.names:
                    local = alias.asname or alias.name
                    if src is not None:
                        mod.imported[local] = (src, alias.name)
                    else:
                        mod.external[local] = f"{base}.{alias.name}"
            elif isinstance(node, ast.Import):
                for alias in node.names:
                    local = alias.asname or alias.name.split(".")[0]
                    mod.external[local] = alias.asname and alias.name or alias.name.split(".")[0]
            elif isinstance(node, ast.ClassDef):
                mod.classes[node.name] = node
        modules[rel] = mod
    return modules


class Classifier:
    """Which classes of the pin are declarations the facade copies verbatim."""

    def __init__(self, modules: dict[str, Module], forced: set[str]) -> None:
        self.modules = modules
        self.forced = forced
        self._kind: dict[tuple[str, str], str | None] = {}

    def resolve(self, mod: Module, name: str) -> tuple[str, str] | None:
        """(module path, class name) a local name of ``mod`` refers to, following re-exports."""
        seen = set()
        current, target = mod, name
        while (current.path, target) not in seen:
            seen.add((current.path, target))
            if target in current.classes:
                return current.path, target
            if target in current.imported:
                src, real = current.imported[target]
                nxt = self.modules.get(src) or self.modules.get(src + "/__init__")
                if nxt is None:
                    return None
                current, target = nxt, real
                continue
            return None
        return None

    def _external(self, mod: Module, expr: ast.expr) -> object | None:
        """The object a base outside the package names (``Exception``, ``asyncio.CancelledError``)."""
        text = ast.unparse(expr)
        head, _, rest = text.partition(".")
        if head in mod.external:
            target = mod.external[head]
        elif head in vars(builtins) and head not in mod.imported and head not in mod.classes:
            target = f"builtins.{head}"
        else:
            return None
        try:
            module_name, _, attr = target.rpartition(".")
            obj = getattr(importlib.import_module(module_name), attr) if module_name else importlib.import_module(attr)
        except (ImportError, AttributeError):
            try:
                obj = importlib.import_module(target)
            except ImportError:
                return None
        for part in rest.split(".") if rest else []:
            obj = getattr(obj, part, None)
        return obj

    def kind(self, path: str, name: str) -> str | None:
        """``protocol`` / ``abc`` / ``exception`` / ``enum`` for a verbatim class, else None."""
        key = (path, name)
        if key in self._kind:
            return self._kind[key]
        self._kind[key] = None  # cycle guard
        mod = self.modules[path]
        node = mod.classes[name]
        result: str | None = None
        if f"{dotted(path)}.{name}" not in self.forced:
            for base in node.bases:
                core = base.value if isinstance(base, ast.Subscript) else base
                text = ast.unparse(core)
                if text in ("Protocol", "typing.Protocol"):
                    result = "protocol"
                    break
                if text in ("ABC", "abc.ABC"):
                    result = "abc"
                    break
                local = text if isinstance(core, ast.Name) else None
                resolved = self.resolve(mod, local) if local else None
                if resolved:
                    inherited = self.kind(*resolved)
                    if inherited in ("exception", "enum"):
                        result = inherited
                        break
                    continue
                obj = self._external(mod, core)
                if isinstance(obj, type) and issubclass(obj, BaseException):
                    result = "exception"
                    break
                if isinstance(obj, type) and issubclass(obj, enum.Enum):
                    result = "enum"
                    break
            for kw in node.keywords:
                if kw.arg == "metaclass" and ast.unparse(kw.value) in ("ABCMeta", "abc.ABCMeta"):
                    result = "abc"
        self._kind[key] = result
        return result


def _names_in(expr: ast.expr) -> set[str]:
    return {n.id for n in ast.walk(expr) if isinstance(n, ast.Name)}


def is_alias(mod: Module, expr: ast.expr | None) -> bool:
    """A typing alias the facade copies: no call into the package at import time."""
    if expr is None:
        return False
    if isinstance(expr, ast.Name):
        return True
    if isinstance(expr, ast.Call):
        func = ast.unparse(expr.func).split(".")[-1]
        return func in _TYPEVAR_CALLS and not _calls_into_package(mod, expr, skip=expr)
    if isinstance(expr, ast.Subscript) and isinstance(expr.value, (ast.Name, ast.Attribute)):
        return not _calls_into_package(mod, expr)
    if isinstance(expr, ast.BinOp) and isinstance(expr.op, ast.BitOr):
        return all(
            isinstance(side, ast.Constant) and side.value is None or is_alias(mod, side)
            for side in (expr.left, expr.right)
        )
    return False


def _calls_into_package(mod: Module, expr: ast.expr, skip: ast.AST | None = None) -> bool:
    for node in ast.walk(expr):
        if isinstance(node, ast.Call) and node is not skip:
            head = ast.unparse(node.func).split(".")[0]
            if head not in mod.external and head not in vars(builtins):
                return True
    return False


@dataclass
class Rendered:
    text: str
    kind: str
    stubs: list[str]
    verbatim: list[str]
    aliases: list[str]


def _segment(mod: Module, node: ast.stmt) -> str:
    """The pin's source text of a statement, decorators included."""
    lines = mod.source.splitlines(keepends=True)
    start = min([node.lineno] + [d.lineno for d in getattr(node, "decorator_list", [])]) - 1
    return "".join(lines[start: node.end_lineno])


def _targets(node: ast.stmt) -> list[str]:
    targets = node.targets if isinstance(node, ast.Assign) else [node.target]
    names: list[str] = []
    for target in targets:
        for sub in ast.walk(target):
            if isinstance(sub, ast.Name):
                names.append(sub.id)
    return names


def is_dataclass_node(node: ast.ClassDef) -> bool:
    """Whether the pin decorates the class with ``dataclass`` (bare or called)."""
    for dec in node.decorator_list:
        core = dec.func if isinstance(dec, ast.Call) else dec
        if ast.unparse(core).split(".")[-1] == "dataclass":
            return True
    return False


def dataclass_methods(node: ast.ClassDef) -> list[str]:
    """Functions the class body defines: what keeps a dataclass from being copied."""
    return [stmt.name for stmt in node.body if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef))]


def render(mod: Module, classifier: Classifier, forced: set[str], short: str,
           built: dict[str, set[str]] | None = None,
           python_dataclasses: dict[str, set[str]] | None = None) -> Rendered:
    qual = dotted(mod.path)
    out: list[str] = []
    stubs: list[str] = []
    verbatim: list[str] = []
    aliases: list[str] = []
    imports_only = True
    from_ext = (built or {}).get(mod.path, set())
    copied_dataclasses = (python_dataclasses or {}).get(mod.path, set())
    used_ext: set[str] = set()
    body = list(mod.tree.body)
    if body and isinstance(body[0], ast.Expr) and isinstance(body[0].value, ast.Constant):
        out.append(_segment(mod, body[0]))
        body = body[1:]
    future = [n for n in body if isinstance(n, ast.ImportFrom) and n.module == "__future__"]
    for node in future:
        out.append(_segment(mod, node))
    out.append("from protocore._rs import _Unbuilt\n")

    namespace = "protocore._rs" + ("" if qual == "protocore" else qual[len("protocore"):])

    def stub(name: str) -> None:
        if name in from_ext:
            used_ext.add(name)
            out.append(f"from {namespace} import {name} as {name}\n")
            return
        stubs.append(name)
        out.append(f'{name} = _Unbuilt("{qual}.{name}")\n')

    for node in body:
        if node in future or _type_checking(node):
            continue
        if isinstance(node, (ast.Import, ast.ImportFrom, ast.Try)):
            out.append(_segment(mod, node))
            continue
        if isinstance(node, ast.Expr):
            continue
        if isinstance(node, ast.ClassDef):
            imports_only = False
            if classifier.kind(mod.path, node.name) or node.name in copied_dataclasses:
                verbatim.append(node.name)
                out.append("\n\n" + _segment(mod, node) + "\n\n")
            else:
                stub(node.name)
            continue
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            imports_only = False
            stub(node.name)
            continue
        if isinstance(node, ast.TypeAlias):
            imports_only = False
            aliases.append(node.name.id)
            out.append(_segment(mod, node))
            continue
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            names = _targets(node)
            if names == ["__all__"]:
                out.append(_segment(mod, node))
                continue
            if node.value is None:
                continue
            imports_only = False
            if len(names) == 1 and f"{qual}.{names[0]}" not in forced and is_alias(mod, node.value) \
                    and not (isinstance(node, ast.Assign) and len(node.targets) != 1) \
                    and isinstance((node.targets[0] if isinstance(node, ast.Assign) else node.target), ast.Name):
                aliases.append(names[0])
                out.append(_segment(mod, node))
            else:
                for name in names:
                    stub(name)
            continue
        raise SystemExit(f"{mod.path}: no rule for a top-level {type(node).__name__} at line {node.lineno}")
    if from_ext - used_ext:
        names = ", ".join(f"{qual}.{n}" for n in sorted(from_ext - used_ext))
        raise SystemExit(
            f"{_shown(NATIVE_FRAGMENTS)} names {names}: the facade copies it from the pin "
            "(a Protocol, ABC, exception, Enum or typing alias) or the module does not bind it at top level, "
            "so there is no stand-in for the extension to replace"
        )
    if not stubs:
        out.remove("from protocore._rs import _Unbuilt\n")
    if imports_only:
        kind = "barrel"
    elif verbatim:
        kind = "hybrid"
    elif not stubs and aliases and not used_ext:
        kind = "alias-only"
    else:
        kind = "native"
    text = HEADER.format(source=mod.path + ".py", short=short) + "".join(
        part if part.endswith("\n") else part + "\n" for part in out
    )
    while "\n\n\n\n" in text:
        text = text.replace("\n\n\n\n", "\n\n\n")
    text = text.rstrip("\n") + "\n"
    return Rendered(text, kind, stubs, verbatim, aliases)


def load_overrides() -> dict[str, str]:
    if not OVERRIDES.exists():
        return {}
    data = tomllib.loads(OVERRIDES.read_text(encoding="utf-8"))
    forced: dict[str, str] = {}
    for entry in data.get("stub", []):
        reason = " ".join(entry.get("reason", "").split())
        if not reason:
            raise SystemExit(f"{OVERRIDES}: {entry} gives no reason")
        forced[entry["name"]] = reason
    return forced


def _shown(path: Path) -> Path:
    """A path as messages show it: relative to the repository when it is inside."""
    return path.relative_to(REPO_ROOT) if path.is_relative_to(REPO_ROOT) else path


def native_required() -> set[str]:
    """Dataclasses ``export/native_classes.toml`` says the extension must build."""
    if not NATIVE_CLASSES.exists():
        return set()
    data = tomllib.loads(NATIVE_CLASSES.read_text(encoding="utf-8"))
    return {entry["name"] for entry in data.get("class", []) if entry.get("native_required")}


def load_native_names(modules: dict[str, Module]) -> dict[str, set[str]]:
    """Names the extension builds, by module path, merged from ``native.d``."""
    return load_fragments(modules)[0]


def load_fragments(modules: dict[str, Module]) -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    """Names the extension builds and dataclasses the facade copies, by module path.

    Each fragment is ``export/facade/native.d/<area>.toml`` with
    ``area = "<area>"``, ``names = ["protocore.<module>.<Name>", ...]`` and,
    optionally, ``dataclass_python = ["protocore.<module>.<Class>", ...]``.
    Merging refuses a fragment whose ``area`` is not its file name, a name
    listed twice (in one list or across both), a name whose module the pin
    does not have, a name the module does not bind at top level, and a name
    of a module whose facade file another area owns (``export/owners.d/``):
    the generated module is a function of its own names only, so it belongs
    to the area whose fragment names them, and two areas never regenerate one
    file. A fragment may instead declare ``module_area = "<area>"``: its
    names are then of modules whose facade file that area owns, so one
    module's names can come from several fragments (a branch building part of
    a large module keeps a fragment of its own and does not edit the owner's);
    such a fragment must itself be owned, in ``export/owners.d/``, by the area
    its file is named after, and ``module_area`` must be an area there.
    A ``dataclass_python`` entry must name a ``@dataclass`` of the pin
    whose body defines no function and that ``export/native_classes.toml``
    does not mark ``native_required``.
    """
    built: dict[str, set[str]] = {}
    copied: dict[str, set[str]] = {}
    owner: dict[str, str] = {}
    owners = load_owners()
    required = native_required()
    problems: list[str] = []
    for fragment in sorted(NATIVE_FRAGMENTS.glob("*.toml")) if NATIVE_FRAGMENTS.is_dir() else []:
        rel = _shown(fragment)
        data = tomllib.loads(fragment.read_text(encoding="utf-8"))
        if data.get("area") != fragment.stem:
            problems.append(f"{rel}: area = {data.get('area')!r}, not {fragment.stem!r}")
            continue
        module_area = data.get("module_area", fragment.stem)
        if module_area != fragment.stem:
            if module_area not in owners.areas:
                problems.append(f"{rel}: module_area = {module_area!r} is not an area of export/owners.d/")
                continue
            fragment_owner = owners.owner_of(str(_shown(fragment)))
            if fragment_owner != fragment.stem:
                problems.append(f"{rel}: a fragment with module_area must be owned by area {fragment.stem} "
                                f"in export/owners.d/, not {fragment_owner}")
                continue
        entries = [(q, "names") for q in data.get("names", [])]
        entries += [(q, "dataclass_python") for q in data.get("dataclass_python", [])]
        for qualname, listed in entries:
            if qualname in owner:
                problems.append(f"{qualname} is in both {owner[qualname]} and {fragment.stem}")
                continue
            owner[qualname] = fragment.stem
            module, _, name = qualname.rpartition(".")
            path = module_path(module)
            mod = modules.get(path or "") or modules.get(f"{path}/__init__")
            if mod is None:
                problems.append(f"{rel}: {qualname}: the pin has no module {module}")
                continue
            bound = set(mod.classes) | {
                node.name for node in mod.tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
            } | {n for node in mod.tree.body if isinstance(node, (ast.Assign, ast.AnnAssign)) for n in _targets(node)}
            if name not in bound:
                problems.append(f"{rel}: {qualname}: {module} binds no {name} at top level")
                continue
            facade_file = f"python/protocore/{mod.path}.py"
            file_owner = owners.owner_of(facade_file)
            if file_owner != module_area:
                problems.append(f"{rel}: {qualname}: {facade_file} belongs to area {file_owner}, not {module_area} "
                                "(export/owners.d/)")
                continue
            if listed == "dataclass_python":
                node = mod.classes.get(name)
                if node is None or not is_dataclass_node(node):
                    problems.append(f"{rel}: {qualname}: dataclass_python names no @dataclass of the pin")
                    continue
                if qualname in required:
                    problems.append(f"{rel}: {qualname}: {NATIVE_CLASSES.relative_to(REPO_ROOT)} marks it "
                                    "native_required")
                    continue
                if dataclass_methods(node):
                    problems.append(f"{rel}: {qualname}: dataclass_python names a class with functions "
                                    f"({', '.join(dataclass_methods(node))}); copying it would leave logic in Python")
                    continue
                copied.setdefault(mod.path, set()).add(name)
                continue
            built.setdefault(mod.path, set()).add(name)
    if problems:
        for line in problems:
            print(f"FAIL  {line}", file=sys.stderr)
        raise SystemExit(f"the fragments of {_shown(NATIVE_FRAGMENTS)} do not merge: {len(problems)} problems")
    return built, copied


def load_pin_modules(modules: dict[str, Module]) -> dict[str, str]:
    """Modules the facade keeps as the pin's file, by module path, with the fragment that lists them.

    A fragment lists them as ``pin_modules = ["protocore.<module>", ...]``.
    Merging refuses a module the pin does not have, one listed twice, one the
    generator copies as a shim already, one whose facade file the fragment's
    area (or its ``module_area``) does not own, and one whose pin file
    imports anything of the package: the point of keeping the file is that it
    loads on its own, without the package. A fragment lists under
    ``pin_python_modules`` a module kept as the pin's file for another
    reason, which is held to every check but the last: a host subclasses its
    classes and reaches into their state, which only the pin's own classes
    hold as the pin does, and the file imports the package as the pin's does.
    That a fragment lists no names of such a module is checked when the
    facade is built (:func:`build`).
    """
    owners = load_owners()
    listed: dict[str, str] = {}
    problems: list[str] = []
    for fragment in sorted(NATIVE_FRAGMENTS.glob("*.toml")) if NATIVE_FRAGMENTS.is_dir() else []:
        rel = _shown(fragment)
        data = tomllib.loads(fragment.read_text(encoding="utf-8"))
        module_area = data.get("module_area", fragment.stem)
        listings = [(key, qualname, key == "pin_modules")
                    for key in ("pin_modules", "pin_python_modules") for qualname in data.get(key, [])]
        for key, qualname, pure in listings:
            path = module_path(qualname)
            mod = modules.get(path or "") or modules.get(f"{path}/__init__")
            if mod is None:
                problems.append(f"{rel}: {key}: the pin has no module {qualname}")
                continue
            if mod.path in listed:
                problems.append(f"{qualname} is kept as the pin's file by both {listed[mod.path]} and {fragment.stem}")
                continue
            if is_shim(mod.path):
                problems.append(f"{rel}: {key}: {qualname} is a shim of the generator already")
                continue
            facade_file = f"python/protocore/{mod.path}.py"
            file_owner = owners.owner_of(facade_file)
            if file_owner != module_area:
                problems.append(f"{rel}: {key}: {facade_file} belongs to area {file_owner}, not {module_area} "
                                "(export/owners.d/)")
                continue
            def of_package(name: str | None) -> bool:
                return name is not None and (name == "protocore" or name.startswith("protocore."))

            lines = sorted(
                node.lineno for node in ast.walk(mod.tree)
                if isinstance(node, ast.ImportFrom) and (node.level or of_package(node.module))
                or isinstance(node, ast.Import) and any(of_package(a.name) for a in node.names)
            )
            if pure and lines:
                problems.append(f"{rel}: {key}: the pin's {mod.path}.py imports from the package "
                                f"(line {', '.join(map(str, lines))}), so it does not load on its own")
                continue
            listed[mod.path] = fragment.stem
    if problems:
        for line in problems:
            print(f"FAIL  {line}", file=sys.stderr)
        raise SystemExit(f"the pin_modules of {_shown(NATIVE_FRAGMENTS)} do not merge: {len(problems)} problems")
    return listed


def build(root: Path) -> tuple[dict[Path, bytes], dict[str, Rendered]]:
    short = pin()[:7]
    forced = set(load_overrides())
    modules = load_modules(root)
    classifier = Classifier(modules, forced)
    built, copied = load_fragments(modules)
    kept = load_pin_modules(modules)
    files: dict[Path, bytes] = {}
    rendered: dict[str, Rendered] = {}
    for path, mod in modules.items():
        rel = Path(path + ".py")
        source_file = root / "protocore" / rel
        if path in kept:
            if path in built or path in copied:
                raise SystemExit(f"{_shown(NATIVE_FRAGMENTS)} names "
                                 f"{sorted(built.get(path, set()) | copied.get(path, set()))} "
                                 f"of {dotted(path)}, a module {kept[path]}.toml keeps as the pin's file "
                                 "(pin_modules)")
            files[rel] = source_file.read_bytes()
            rendered[path] = Rendered("", "shim", [], [], [])
            continue
        if is_shim(path):
            if path in built or path in copied:
                raise SystemExit(f"{_shown(NATIVE_FRAGMENTS)} names "
                                 f"{sorted(built.get(path, set()) | copied.get(path, set()))} "
                                 f"of {dotted(path)}, a module the facade copies from the pin as it is")
            files[rel] = source_file.read_bytes()
            rendered[path] = Rendered("", "shim", [], [], [])
            continue
        result = render(mod, classifier, forced, short, built, copied)
        files[rel] = result.text.encode("utf-8")
        rendered[path] = result
    unknown = forced - {
        f"{dotted(p)}.{n}" for p, m in modules.items() for n in m.classes
    } - {f"{dotted(p)}.{n}" for p, m in modules.items() for node in m.tree.body
         if isinstance(node, (ast.Assign, ast.AnnAssign)) for n in _targets(node)}
    if unknown:
        raise SystemExit(f"{OVERRIDES} names declarations the pin does not have: {sorted(unknown)}")
    for pattern in DATA_GLOBS:
        for data in sorted((root / "protocore").glob(pattern)):
            files[data.relative_to(root / "protocore")] = data.read_bytes()
    clash = sorted(str(rel) for rel in files if is_hand_written(rel))
    if clash:
        raise SystemExit(f"the pin has {clash}, which this package writes by hand")
    return files, rendered


def module_kind(root: Path | None = None) -> dict[str, str]:
    """Kind of every pin module, by module path: what SOURCE_MAP.toml freezes."""
    _, rendered = build(root or pinned_tree())
    return {path: r.kind for path, r in rendered.items()}


def is_extension(rel: Path) -> bool:
    """The compiled extension an installed package carries beside the facade."""
    return len(rel.parts) == 1 and rel.name.startswith("_rs.") and rel.suffix in (".so", ".pyd")


def current_files(base: Path = FACADE) -> dict[Path, bytes]:
    """The generated part of the package at ``base`` as it is now (hand-written paths and the extension left out)."""
    found: dict[Path, bytes] = {}
    for file in sorted(base.rglob("*")):
        if file.is_file() and "__pycache__" not in file.parts:
            rel = file.relative_to(base)
            if not is_hand_written(rel) and not is_extension(rel):
                found[rel] = file.read_bytes()
    return found


def hand_written(base: Path = FACADE) -> list[str]:
    """The hand-written paths of the package at ``base`` that exist now."""
    return sorted(
        file.relative_to(base).as_posix() for file in base.rglob("*")
        if file.is_file() and "__pycache__" not in file.parts and is_hand_written(file.relative_to(base))
    )


def installed_package(python: str) -> Path:
    """The directory of the ``protocore`` package ``python`` imports, found without importing it."""
    probe = ("import importlib.util; s = importlib.util.find_spec('protocore'); "
             "print(s.submodule_search_locations[0] if s and s.submodule_search_locations else '')")
    # A relative path is the caller's; the probe runs from "/", away from any source tree.
    exe = os.path.abspath(python) if os.sep in python else python
    out = subprocess.run([exe, "-P", "-c", probe], capture_output=True, text=True, cwd="/")
    where = out.stdout.strip()
    if out.returncode != 0 or not where:
        raise SystemExit(f"{python} has no protocore package installed: {out.stderr.strip()}")
    found = Path(where).resolve()
    if found == FACADE.resolve():
        raise SystemExit(f"{python} imports protocore from the source tree {found}, not from an installed wheel")
    return found


def generator_stamp() -> dict[str, str]:
    """sha256 of what decides how a module renders besides the pin and the fragments."""
    import hashlib

    return {
        path.relative_to(REPO_ROOT).as_posix(): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in (Path(__file__).resolve(), OVERRIDES)
    }


def frozen_problems() -> list[str]:
    want: dict[str, str] = {}
    if FROZEN.exists():
        for line in FROZEN.read_text(encoding="utf-8").splitlines():
            if line.strip() and not line.startswith("#"):
                digest, _, path = line.partition("  ")
                want[path.strip()] = digest.strip()
    have = generator_stamp()
    return [f"{path} is not the frozen generator (sha256 {have[path][:12]}, {FROZEN.relative_to(REPO_ROOT)} "
            f"says {want.get(path, 'nothing')[:12]}); a generator change lands with a full --write and a new stamp"
            for path in have if want.get(path) != have[path]]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--stubs", action="store_true", help="print stand-ins per module as JSON")
    mode.add_argument("--stamp", action="store_true", help="print the stamp of the generator for export/facade/FROZEN")
    parser.add_argument("--installed", metavar="PYTHON",
                        help="with --check: compare the package this interpreter imports, not python/protocore")
    parser.add_argument("--upstream", type=Path, default=None,
                        help="the pinned tree to read (default: export/scripts/_upstream.pinned_tree())")
    args = parser.parse_args()
    if args.installed and not args.check:
        parser.error("--installed goes with --check")
    if args.stamp:
        print("# sha256 of the facade generator and its overrides; written by gen_facade.py --stamp.\n"
              "# Changing either re-renders modules of every area: it lands on its own, with a full --write.")
        for path, digest in generator_stamp().items():
            print(f"{digest}  {path}")
        return 0
    root = args.upstream.resolve() if args.upstream else pinned_tree()
    files, rendered = build(root)
    total = sum(len(r.stubs) for r in rendered.values())
    kinds: dict[str, int] = {}
    for r in rendered.values():
        kinds[r.kind] = kinds.get(r.kind, 0) + 1
    if args.stubs:
        print(json.dumps({path: r.stubs for path, r in sorted(rendered.items())}, indent=1))
        return 0
    if args.write:
        for rel in current_files():
            if rel not in files:
                (FACADE / rel).unlink()
        for directory in sorted((d for d in FACADE.rglob("*") if d.is_dir()), reverse=True):
            if not any(directory.iterdir()):
                directory.rmdir()
        for rel, data in files.items():
            dest = FACADE / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
        print(f"wrote {FACADE.relative_to(REPO_ROOT)}: {len(rendered)} modules, {total} stand-ins, kinds {kinds}")
        return 0
    base = installed_package(args.installed) if args.installed else FACADE
    shown = base.as_posix() if args.installed else FACADE.relative_to(REPO_ROOT).as_posix()
    have = current_files(base)
    problems = [f"missing {rel}" for rel in sorted(set(files) - set(have))]
    problems += [f"not generated {rel}" for rel in sorted(set(have) - set(files))]
    problems += [f"differs {rel}" for rel in sorted(set(files) & set(have)) if files[rel] != have[rel]]
    for line in problems[:40]:
        kind, _, rel = line.rpartition(" ")
        print(f"FAIL  {shown}/{rel}: {kind}")
    frozen = frozen_problems()
    for line in frozen:
        print(f"FAIL  {line}")
    if frozen and not problems:
        return 1
    if problems:
        print("run: python3 export/scripts/gen_facade.py --write" + (" and reinstall the wheel" if args.installed else ""))
        return 1
    built = sum(1 for r in rendered.values() for line in r.text.splitlines() if line.startswith("from protocore._rs") and " as " in line)
    print(f"owned elsewhere, not compared: {', '.join(hand_written(base)) or '(none)'}")
    print(f"{shown} is what the pin gives: {len(rendered)} modules, {built} names from the extension, "
          f"{total} stand-ins, kinds {kinds}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
