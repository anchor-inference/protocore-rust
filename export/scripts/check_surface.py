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
* every model class carries ``model_dump`` / ``model_dump_json`` /
  ``model_validate``, which the drop-in promises in place of ``BaseModel``;
* every model field is readable off a constructed instance, whenever the class
  can be built from synthesised values for its required fields;
* a field holding another model reads back as that model, not as a plain
  mapping — a host that reaches through one would otherwise get a ``dict``;
* every name a module declares is named in that module's ``__all__``, so a
  consumer importing it is told the same thing the reference tells it;
* every class upstream writes in Python can be subclassed on the wheel, and a
  subclass of a frozen model still refuses assignment the way its base does —
  an extension type is not a base and holds no ``__dict__`` unless it says so,
  so neither follows from the class merely existing;
* every class carries the annotations its class body states, spelled the way the
  declaring module spells them, and every name one of them is written in is
  bound in the module a reader resolves it in — ``typing.get_type_hints`` reads
  an annotation in the namespace of the module that declares the class, so a
  name missing there turns a readable declaration into a ``NameError``.

Exit code is non-zero when anything is missing, so this can gate a build.
"""
from __future__ import annotations

import argparse
import ast
import builtins
import importlib
import json
import sys
from enum import StrEnum
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _upstream import pinned_tree  # noqa: E402

BUILTIN_NAMES = set(dir(builtins))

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
    # A leading underscore is not private here: the export preserves upstream
    # identifiers as written, and a consumer that reads one off the reference
    # reads it off this wheel too. Dunders are the interpreter's, not ours.
    return {
        k: v for k, v in out.items()
        if not (k.startswith("__") and k.endswith("__"))
    }


def _init_attributes(node: ast.ClassDef) -> list[str]:
    """Attributes a class assigns to itself in ``__init__``.

    Upstream states part of a class's surface there rather than in the body —
    a registry's table, a lock — and a caller reads them off the instance. A
    walk over the class body alone cannot see them.
    """
    found: list[str] = []
    for stmt in node.body:
        if not isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        if stmt.name != "__init__":
            continue
        for inner in ast.walk(stmt):
            targets = []
            if isinstance(inner, ast.Assign):
                targets = inner.targets
            elif isinstance(inner, ast.AnnAssign):
                targets = [inner.target]
            for target in targets:
                if (
                    isinstance(target, ast.Attribute)
                    and isinstance(target.value, ast.Name)
                    and target.value.id == "self"
                    and not target.attr.startswith("__")
                    and target.attr not in found
                ):
                    found.append(target.attr)
    return found


def _class_members(node: ast.ClassDef) -> list[tuple[str, str]]:
    members: list[tuple[str, str]] = []
    for stmt in node.body:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            # A leading underscore is a readability signal upstream, not an
            # export boundary: a caller that reads one off the reference
            # reads it off this wheel too.
            if stmt.name.startswith("__"):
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


def _stated_annotations(node: ast.ClassDef) -> dict[str, str]:
    """What the class body states about itself, name by annotation.

    Every module in the tree begins ``from __future__ import annotations``, so
    the annotation a caller reads back off the reference is the text of the
    expression, rendered the way ``ast.unparse`` renders it.
    """
    return {
        stmt.target.id: ast.unparse(stmt.annotation)
        for stmt in node.body
        if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name)
    }


def _annotation_names(node: ast.ClassDef) -> set[str]:
    """Every name the class's annotations are written in."""
    names: set[str] = set()
    for stmt in node.body:
        if not (isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name)):
            continue
        for inner in ast.walk(stmt.annotation):
            if isinstance(inner, ast.Name):
                names.add(inner.id)
    return names - BUILTIN_NAMES


def _bound_on_import(body: list[ast.stmt]) -> set[str]:
    """Every name a module binds by being imported.

    A name bound only under ``if TYPE_CHECKING`` is not one: the reference
    cannot resolve an annotation written in it either, and a caller reading that
    annotation is refused by both. So this is the set the wheel has to match,
    rather than every name the source mentions.
    """
    bound: set[str] = set()
    for stmt in body:
        if isinstance(stmt, (ast.Import, ast.ImportFrom)):
            for alias in stmt.names:
                bound.add(alias.asname or alias.name.split(".")[0])
        elif isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            bound.add(stmt.name)
        elif isinstance(stmt, ast.Assign):
            bound.update(t.id for t in stmt.targets if isinstance(t, ast.Name))
        elif isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
            bound.add(stmt.target.id)
        elif isinstance(stmt, ast.If):
            if ast.unparse(stmt.test).endswith("TYPE_CHECKING"):
                continue
            bound |= _bound_on_import(stmt.body)
            bound |= _bound_on_import(stmt.orelse)
        elif isinstance(stmt, ast.Try):
            for branch in (stmt.body, stmt.orelse, stmt.finalbody):
                bound |= _bound_on_import(branch)
    return bound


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


# The methods the drop-in promises on every model in place of a pydantic base
# class. A host reaches for these on any model it is handed, so a class that
# has some of them and not others is a gap the upstream suite cannot see:
# upstream inherits all of them from BaseModel and so never tests for them.
MODEL_API = (
    "model_dump",
    "model_dump_json",
    "model_validate",
    "model_validate_json",
    "model_copy",
    "model_fields",
    "model_json_schema",
)


def _model_fields(node: ast.ClassDef) -> list[tuple[str, str, bool]]:
    """Return (name, annotation, has_default) for each declared model field."""
    fields = []
    for stmt in node.body:
        if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
            continue
        name = stmt.target.id
        if name.startswith("_") or name == "model_config":
            continue
        annotation = ast.unparse(stmt.annotation)
        default = stmt.value is not None
        fields.append((name, annotation, default))
    return fields


def _synthesise(annotation: str, module: object, depth: int = 0) -> object:
    """Build a plausible value for an annotation, so a model can be constructed."""
    a = annotation.strip()
    if a.startswith("Annotated["):
        a = a[len("Annotated["):].rsplit(",", 1)[0].strip()
    if "|" in a:
        head = a.split("|")[0].strip()
        if head != a:
            return _synthesise(head, module, depth)
    if a.startswith("Literal["):
        first = a[len("Literal["):-1].split(",")[0].strip()
        return ast.literal_eval(first)
    for prefix, value in (
        ("list", []), ("Sequence", []), ("tuple", ()), ("dict", {}),
        ("Mapping", {}), ("set", set()), ("frozenset", frozenset()),
    ):
        if a.startswith(prefix):
            return value
    simple = {
        "str": "x", "int": 1, "float": 1.0, "bool": True,
        "Any": "x", "bytes": b"x", "None": None,
    }
    if a in simple:
        return simple[a]
    if a == "datetime":
        from datetime import UTC, datetime
        return datetime.now(UTC)
    referenced = getattr(module, a, None)
    if referenced is None:
        referenced = NAME_INDEX.get(a)
    if referenced is not None and isinstance(referenced, type):
        if issubclass(referenced, StrEnum):
            return list(referenced)[0]
        if all(hasattr(referenced, m) for m in MODEL_API):
            return _build_nested(referenced, depth)
    raise LookupError(a)


# class name -> (ClassDef, defining module) for every model upstream declares,
# so a nested field can be synthesised from its own declaration rather than
# guessed at.
MODEL_DECLS: dict[str, tuple[ast.ClassDef, object]] = {}

# Every public type upstream exposes anywhere, so a field annotated with a name
# its own module merely imports can still be synthesised.
NAME_INDEX: dict[str, object] = {}


def _build_nested(cls: type, depth: int = 0) -> object:
    """Construct a nested model from its upstream declaration."""
    if depth > 3:
        raise LookupError(cls.__name__)
    entry = MODEL_DECLS.get(cls.__name__)
    if entry is None:
        raise LookupError(cls.__name__)
    node, module = entry
    kwargs = {}
    for name, annotation, has_default in _model_fields(node):
        if has_default:
            continue
        kwargs[name] = _synthesise(annotation, module, depth + 1)
    try:
        return cls(**kwargs)
    except Exception as exc:  # a value we could not fabricate; inconclusive
        raise LookupError(cls.__name__) from exc


# The bases upstream writes for an enumeration. Python refuses to extend an
# enumeration that has members, so the wheel has to refuse too; every other
# class upstream writes is an ordinary Python class and can be extended.
ENUM_BASES = ("StrEnum", "IntEnum", "Enum", "IntFlag", "Flag")


def _subclass_of(cls: type) -> type:
    """Derive from a class the way a consumer's ``class Sub(Base):`` does."""
    meta = type(cls)
    name = f"_Sub{cls.__name__}"
    namespace = meta.__prepare__(name, (cls,)) if hasattr(meta, "__prepare__") else {}
    return meta(name, (cls,), namespace)  # type: ignore[call-overload]


def _check_subclassing(qual: str, cls: object, bases: list[str]) -> list[str]:
    """A class upstream writes in Python is a base; the wheel's has to be one."""
    if not isinstance(cls, type):
        return []
    enum = any(base.split(".")[-1] in ENUM_BASES for base in bases)
    try:
        _subclass_of(cls)
    except Exception as exc:
        if enum:
            return []
        return [f"{qual} cannot be subclassed: {exc}"]
    if enum:
        return [f"{qual} can be extended; an enumeration with members cannot"]
    return []


def _check_frozen_subclass(qual: str, cls: type, kwargs: dict) -> list[str]:
    """A subclass of a frozen model refuses assignment the way its base does."""
    try:
        base = cls(**kwargs)
    except Exception:
        return []
    field = next(iter(kwargs), None)
    if field is None:
        return []
    try:
        setattr(base, field, kwargs[field])
    except Exception as exc:
        refused = type(exc)
    else:
        return []  # the base takes an assignment; a subclass may too
    try:
        sub = _subclass_of(cls)(**kwargs)
    except Exception:
        return []
    try:
        setattr(sub, field, kwargs[field])
    except Exception as exc:
        if not isinstance(exc, refused):
            return [
                f"{qual} subclass refuses assignment with {type(exc).__name__}, "
                f"the base with {refused.__name__}"
            ]
        return []
    return [f"{qual} subclass takes an assignment its base refuses"]


def _check_all(modname: str, wheel_mod: object, declared: list[str]) -> list[str]:
    """Every name the module declares is named in its ``__all__``.

    The reference declares its names in the module a consumer imports them
    from, so an import of one works whether or not ``__all__`` mentions it.
    Here the same name is imported from the extension and bound again, which a
    checker reads as a private binding unless the module says otherwise.
    """
    exported = getattr(wheel_mod, "__all__", None)
    if exported is None:
        return [f"{modname} declares no __all__"]
    missing = [name for name in declared if name not in exported]
    return [f"{modname}.{name} is not in __all__" for name in sorted(missing)]


def _check_model_instance(qual: str, cls: object, node: ast.ClassDef, module: object) -> list[str]:
    """Construct the model from synthesised values and read every field back."""
    fields = _model_fields(node)
    required = [(n, a) for n, a, has_default in fields if not has_default]
    try:
        kwargs = {name: _synthesise(annotation, module) for name, annotation in required}
    except LookupError:
        return []  # an annotation we cannot fabricate; not a wheel defect
    try:
        instance = cls(**kwargs)  # type: ignore[operator]
    except Exception:
        return []  # constructor refused our guess; the field probe is inconclusive
    problems = _check_frozen_subclass(qual, cls, kwargs)  # type: ignore[arg-type]
    for name, _annotation, _has_default in fields:
        if not hasattr(instance, name):
            problems.append(f"{qual}.{name} (field) not readable on an instance")
            continue
        expected = kwargs.get(name)
        if expected is None or isinstance(expected, (str, int, float, bool, list, tuple, dict, set, frozenset)):
            continue
        got = getattr(instance, name)
        if not isinstance(got, type(expected)):
            problems.append(
                f"{qual}.{name} reads back as {type(got).__name__}, "
                f"not {type(expected).__name__}"
            )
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
    parser.add_argument(
        "--upstream", type=Path, default=None,
        help="upstream tree to read (default: the pinned commit)",
    )
    parser.add_argument("--skip-unimported", action="store_true",
                        help="report a module the wheel cannot import as skipped, not failed")
    args = parser.parse_args()
    if args.upstream is None:
        args.upstream = pinned_tree()

    problems: list[str] = []
    skipped: list[str] = []
    checked = 0

    for modname, path in _iter_upstream_modules(args.upstream, args.subtree):
        try:
            declaring = importlib.import_module(modname)
        except Exception:
            continue
        for name in dir(declaring):
            if not name.startswith("_"):
                NAME_INDEX.setdefault(name, getattr(declaring, name))
        for node in ast.parse(path.read_text()).body:
            if isinstance(node, ast.ClassDef) and any(
                ast.unparse(b).endswith("BaseModel") for b in node.bases
            ):
                MODEL_DECLS.setdefault(node.name, (node, declaring))

    for modname, path in _iter_upstream_modules(args.upstream, args.subtree):
        try:
            wheel_mod = importlib.import_module(modname)
        except Exception as exc:
            line = f"{modname}: not importable from the wheel ({type(exc).__name__}: {exc})"
            (skipped if args.skip_unimported else problems).append(line)
            continue
        checked += 1
        tree = ast.parse(path.read_text())

        declared = _public_module_names(path)
        for name, (kind, _bases) in declared.items():
            if f"{modname}.{name}" in ALLOWED_ABSENT:
                continue
            if not hasattr(wheel_mod, name):
                problems.append(f"{modname}.{name} ({kind}) missing from the wheel")
        problems.extend(_check_all(modname, wheel_mod, [
            name for name in declared
            if f"{modname}.{name}" not in ALLOWED_ABSENT
        ]))

        for node in tree.body:
            if not isinstance(node, ast.ClassDef):
                continue
            bases = [ast.unparse(b) for b in node.bases]
            cls = getattr(wheel_mod, node.name, None)
            if cls is None:
                continue
            qual = f"{modname}.{node.name}"
            problems.extend(_check_subclassing(qual, cls, bases))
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
            for member in MODEL_API:
                if not hasattr(cls, member):
                    problems.append(f"{qual}.{member} missing; the drop-in promises it")
            problems.extend(_check_model_instance(qual, cls, node, wheel_mod))

        # Every name the module binds by being imported, which is what a
        # reader has to hand when it resolves an annotation written in it.
        resolvable = _bound_on_import(tree.body) - BUILTIN_NAMES

        # Classes upstream declares that are not models still publish a surface:
        # methods, and the attributes their constructor assigns.
        for node in tree.body:
            if not isinstance(node, ast.ClassDef):
                continue
            cls = getattr(wheel_mod, node.name, None)
            if cls is None:
                continue
            qual = f"{modname}.{node.name}"
            for member, kind in _class_members(node):
                if f"{qual}.{member}" in ALLOWED_ABSENT:
                    continue
                if not hasattr(cls, member):
                    problems.append(f"{qual}.{member} ({kind}) missing from the wheel")
            # A class states its shape in its annotations, and callers read it
            # back with typing.get_type_hints or by walking __annotations__.
            stated = _stated_annotations(node)
            carried = getattr(cls, "__annotations__", {}) or {}
            for name, annotation in stated.items():
                if f"{qual}.{name}" in ALLOWED_ABSENT:
                    continue
                if name not in carried:
                    problems.append(f"{qual}.{name} missing from the type's __annotations__")
                elif carried[name] != annotation:
                    problems.append(
                        f"{qual}.{name} is carried as {carried[name]!r}, "
                        f"the class states {annotation!r}"
                    )
            # An annotation is text, and a reader resolves it in the namespace
            # of the module that declares the class. A name the reference binds
            # there has to be bound here too, or the same read is a NameError.
            for name in sorted(_annotation_names(node) & resolvable):
                if f"{modname}.{name}" in ALLOWED_ABSENT:
                    continue
                if not hasattr(wheel_mod, name):
                    problems.append(
                        f"{qual} is annotated with {name!r}, which {modname} does "
                        "not bind; an annotation is resolved in the module that "
                        "declares the class"
                    )

            wanted = _init_attributes(node)
            if wanted:
                try:
                    instance = cls()  # type: ignore[operator]
                except Exception:
                    continue  # a constructor we cannot satisfy; inconclusive
                for attr in wanted:
                    if f"{qual}.{attr}" in ALLOWED_ABSENT:
                        continue
                    if not hasattr(instance, attr):
                        problems.append(
                            f"{qual}.{attr} (set in __init__) not readable on an instance"
                        )

    for line in skipped:
        print(f"skip  {line}")
    for line in problems:
        print(f"FAIL  {line}")
    print(f"\n{checked} modules checked, {len(problems)} problems, {len(skipped)} skipped")
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
