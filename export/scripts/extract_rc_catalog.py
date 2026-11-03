#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Read the fields of ``LoopConstants`` off the pin into a JSON catalog.

The catalog is the one input of ``gen_runtime_constants.py``, which writes the
Rust value (struct, defaults, field checks, the reading of a document). It is
read from the module's syntax, not by importing it, so it needs nothing but the
pinned tree: every field is ``name: annotation = Field(default=..., ...)``,
and a default that names a module constant (``MAX_DATA_NESTING_DEPTH``) is
resolved from ``protocore/constants.py`` of the same tree.

What the class declares to Python (annotations as types, schemas, field
info) is not taken from here: that is the model catalog of the types area,
read from the same pin. Both read one declaration, so they cannot disagree on
the fields; ``crates/protocore-py/tests/test_rc_loop_constants.py`` compares
the two.

    python3 export/scripts/extract_rc_catalog.py --write   # refresh the catalog
    python3 export/scripts/extract_rc_catalog.py --check   # the gate's check
"""
from __future__ import annotations

import argparse
import ast
import json
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
from _upstream import pinned_tree  # noqa: E402

RC_MODULE = Path("protocore") / "contracts" / "runtime_constants.py"
CONSTANTS_MODULE = Path("protocore") / "constants.py"
CLASS = "LoopConstants"
PRESET = "LONG_RUN_LOOP_GUARD"
DEST = REPO_ROOT / "export" / "generated" / "runtime_constants_catalog.json"

#: The keywords of ``Field`` a field of the class may state. Anything else is
#: refused: the generator would not know what it means.
CONSTRAINTS = ("gt", "ge", "lt", "le", "min_length")
KNOWN_KEYWORDS = {"default", "description", "json_schema_extra", *CONSTRAINTS}


def _module_constants(tree: ast.Module) -> dict[str, object]:
    """Top-level ``NAME: Final[...] = literal`` and ``NAME = literal`` of a module."""
    found: dict[str, object] = {}
    for node in tree.body:
        target: ast.expr | None = None
        if isinstance(node, ast.AnnAssign) and node.value is not None:
            target = node.target
        elif isinstance(node, ast.Assign) and len(node.targets) == 1:
            target = node.targets[0]
        if not isinstance(target, ast.Name):
            continue
        try:
            found[target.id] = ast.literal_eval(node.value)
        except ValueError:
            continue
    return found


def _value(node: ast.expr, names: dict[str, object]) -> object:
    """A literal, or a name the module imports from ``protocore.constants``."""
    if isinstance(node, ast.Name):
        if node.id not in names:
            raise SystemExit(f"{CLASS}: default names {node.id}, which is not a constant of protocore/constants.py")
        return names[node.id]
    return ast.literal_eval(node)


def _json(value: object) -> object:
    if isinstance(value, tuple):
        return {"tuple": [_json(v) for v in value]}
    if isinstance(value, dict):
        return {str(k): _json(v) for k, v in value.items()}
    return value


def extract(tree_root: Path) -> dict[str, object]:
    source = (tree_root / RC_MODULE).read_text(encoding="utf-8")
    tree = ast.parse(source, filename=str(RC_MODULE))
    names = _module_constants(ast.parse((tree_root / CONSTANTS_MODULE).read_text(encoding="utf-8")))
    cls = next((n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == CLASS), None)
    if cls is None:
        raise SystemExit(f"{CLASS} not found in {RC_MODULE}")
    preset: dict[str, object] | None = None
    for node in tree.body:
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.target.id == PRESET:
            preset = ast.literal_eval(node.value)
    if preset is None:
        raise SystemExit(f"{PRESET} not found in {RC_MODULE}")

    fields: list[dict[str, object]] = []
    for stmt in cls.body:
        if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
            continue
        name = stmt.target.id
        call = stmt.value
        if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Name) and call.func.id == "Field"):
            raise SystemExit(f"{CLASS}.{name}: not declared with Field(...)")
        keywords = {kw.arg: kw.value for kw in call.keywords}
        unknown = sorted(set(keywords) - KNOWN_KEYWORDS)
        if unknown or call.args or None in keywords:
            raise SystemExit(f"{CLASS}.{name}: Field states {unknown or 'positional arguments'}; "
                             "teach gen_runtime_constants.py what they mean first")
        if "default" not in keywords:
            raise SystemExit(f"{CLASS}.{name}: no default; every field of the class has one")
        fields.append({
            "name": name,
            "annotation": ast.unparse(stmt.annotation),
            "default": _json(_value(keywords["default"], names)),
            # A constraint as the module wrote it: the value, and the text
            # Pydantic's message quotes it with.
            "constraints": {
                key: {"value": _value(keywords[key], names), "text": ast.unparse(keywords[key])}
                for key in CONSTRAINTS if key in keywords
            },
            "json_schema_extra": _json(ast.literal_eval(keywords["json_schema_extra"]))
            if "json_schema_extra" in keywords else None,
            "description": ast.literal_eval(keywords["description"]) if "description" in keywords else None,
        })
    return {
        "source": RC_MODULE.as_posix(),
        "class": CLASS,
        "field_count": len(fields),
        "long_run_loop_guard": preset,
        "fields": fields,
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tree", type=Path, default=None,
                        help="upstream tree to read (default: the pinned checkout)")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--write", action="store_true", help=f"write {DEST.relative_to(REPO_ROOT)}")
    mode.add_argument("--check", action="store_true", help="fail when the committed catalog is not what the pin declares")
    args = parser.parse_args(argv)
    root = (args.tree or pinned_tree()).resolve()
    catalog = extract(root)
    text = json.dumps(catalog, indent=1, ensure_ascii=False) + "\n"
    if args.check:
        from _generated import check_generated

        return check_generated(DEST, text, "python3 export/scripts/extract_rc_catalog.py --write")
    if args.write:
        DEST.write_text(text, encoding="utf-8")
        print(f"wrote {DEST.relative_to(REPO_ROOT)} ({catalog['field_count']} fields)", file=sys.stderr)
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
