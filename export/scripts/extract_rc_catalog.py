#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Extract RuntimeConstants fields from upstream into a JSON catalog.

The catalog is the single input for generating the Rust struct, the PyO3
getters, and the Python constructor kwargs. Upstream edits that add, rename,
or retune a field are replayed by re-running this script and regenerating —
not by hand-editing 524 struct fields.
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


def _const(node: ast.AST | None) -> object:
    if node is None:
        return None
    if isinstance(node, ast.Constant):
        return node.value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        inner = _const(node.operand)
        if isinstance(inner, (int, float)):
            return -inner
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.UAdd):
        return _const(node.operand)
    if isinstance(node, ast.Name):
        return {"ref": node.id}
    if isinstance(node, ast.Attribute):
        parts: list[str] = []
        cur: ast.AST = node
        while isinstance(cur, ast.Attribute):
            parts.append(cur.attr)
            cur = cur.value
        if isinstance(cur, ast.Name):
            parts.append(cur.id)
            return {"ref": ".".join(reversed(parts))}
    if isinstance(node, ast.List):
        return [_const(elt) for elt in node.elts]
    if isinstance(node, ast.Tuple):
        return tuple(_const(elt) for elt in node.elts)
    if isinstance(node, ast.Dict):
        return {
            _const(k): _const(v)
            for k, v in zip(node.keys, node.values, strict=True)
            if k is not None
        }
    if isinstance(node, ast.Call):
        # Nested constructor (e.g. TerminalAnswerValidationSpec(...)) — keep the
        # name so a generator can emit a default of that type rather than guess.
        func = node.func
        if isinstance(func, ast.Name):
            return {"call": func.id}
        if isinstance(func, ast.Attribute):
            return {"call": func.attr}
    unparsed = ast.unparse(node) if hasattr(ast, "unparse") else None
    return {"expr": unparsed}


def _ann(node: ast.AST | None) -> str | None:
    if node is None:
        return None
    return ast.unparse(node) if hasattr(ast, "unparse") else None


def _field_kwargs(call: ast.Call) -> dict[str, object]:
    out: dict[str, object] = {}
    for kw in call.keywords:
        if kw.arg is None:
            continue
        out[kw.arg] = _const(kw.value)
    return out


def extract(src: Path) -> dict[str, object]:
    tree = ast.parse(src.read_text(encoding="utf-8"), filename=str(src))
    cls: ast.ClassDef | None = None
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == "RuntimeConstants":
            cls = node
            break
    if cls is None:
        raise SystemExit("RuntimeConstants class not found")

    fields: list[dict[str, object]] = []
    for stmt in cls.body:
        if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
            continue
        name = stmt.target.id
        annotation = _ann(stmt.annotation)
        default: object = None
        states_default = stmt.value is not None
        constraints: dict[str, object] = {}
        description: object = None
        if isinstance(stmt.value, ast.Call):
            func = stmt.value.func
            func_name = None
            if isinstance(func, ast.Name):
                func_name = func.id
            elif isinstance(func, ast.Attribute):
                func_name = func.attr
            if func_name == "Field":
                kwargs = _field_kwargs(stmt.value)
                states_default = "default" in kwargs
                default = kwargs.pop("default", None)
                description = kwargs.pop("description", None)
                kwargs.pop("default_factory", None)
                constraints = kwargs
            else:
                default = _const(stmt.value)
        elif stmt.value is not None:
            default = _const(stmt.value)
        fields.append(
            {
                "name": name,
                "annotation": annotation,
                # A field that states no default of its own builds one per
                # snapshot, and has none to report to a caller reading the model.
                "states_default": states_default,
                "default": default,
                "description": description,
                "constraints": constraints,
            }
        )
    return {
        "source": "protocore/contracts/runtime_constants.py",
        "class": "RuntimeConstants",
        "description": ast.get_docstring(cls, clean=True),
        "field_count": len(fields),
        "fields": fields,
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--src", type=Path, default=None,
        help="runtime_constants.py to read (default: the pinned upstream tree)",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--write",
        action="store_true",
        help="Write export/generated/runtime_constants_catalog.json",
    )
    mode.add_argument(
        "--check",
        action="store_true",
        help="fail when the committed catalog is not what the pin declares",
    )
    args = parser.parse_args(argv)
    src = (args.src or pinned_tree() / RC_MODULE).resolve()
    if not src.is_file():
        print(f"error: missing {src}", file=sys.stderr)
        return 2
    catalog = extract(src)
    text = json.dumps(catalog, indent=2, ensure_ascii=False) + "\n"
    dest = REPO_ROOT / "export" / "generated" / "runtime_constants_catalog.json"
    if args.check:
        from _generated import check_generated

        return check_generated(dest, text, "python3 export/scripts/extract_rc_catalog.py --write")
    if args.write:
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(text, encoding="utf-8")
        print(f"wrote {dest} ({catalog['field_count']} fields)", file=sys.stderr)
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
