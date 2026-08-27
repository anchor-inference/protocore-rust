#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Emit the declared-field table one contract module publishes.

A model tells a caller what it declares: the field names, whether each is
required, and what each is annotated as. A host reads that to decide how to
treat a field it did not write, and an extension type has no declaration to
read it out of — so the declarations are taken from the module that makes them
and spliced into the binding that must answer for them.

    python3 export/scripts/gen_field_annotations.py --write
"""
from __future__ import annotations

import argparse
import ast
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
UPSTREAM = REPO_ROOT.parent / "protocore-community"

# module under protocore/ -> the binding file whose markers are rewritten.
TARGETS = {
    "contracts/verification.py": "crates/protocore-py/src/contracts/verification.rs",
}
BEGIN = "// ---- generated: declared fields ----"
END = "// ---- end generated ----"


def rust_str(text: str) -> str:
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def declared(path: Path) -> list[tuple[str, str, str, bool]]:
    rows: list[tuple[str, str, str, bool]] = []
    for node in ast.parse(path.read_text(encoding="utf-8")).body:
        if not isinstance(node, ast.ClassDef):
            continue
        if not any(ast.unparse(b).endswith("BaseModel") for b in node.bases):
            continue
        for stmt in node.body:
            if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
                continue
            name = stmt.target.id
            if name.startswith("_") or name == "model_config":
                continue
            annotation = ast.unparse(stmt.annotation)
            # A bare declaration is required. One assigned a field descriptor is
            # required only when that descriptor names no default — a leading
            # ellipsis says so outright, and so does the absence of either
            # default keyword.
            required = stmt.value is None
            if isinstance(stmt.value, ast.Call) and ast.unparse(stmt.value.func).endswith(
                "Field"
            ):
                states_ellipsis = (
                    bool(stmt.value.args)
                    and isinstance(stmt.value.args[0], ast.Constant)
                    and stmt.value.args[0].value is Ellipsis
                )
                has_default = any(
                    kw.arg in {"default", "default_factory"} for kw in stmt.value.keywords
                )
                required = states_ellipsis or not has_default
            rows.append((node.name, name, annotation, required))
    return rows


def render(rows: list[tuple[str, str, str, bool]]) -> str:
    lines = [
        BEGIN,
        "//",
        "// Emitted by export/scripts/gen_field_annotations.py from the module that",
        "// declares them. Do not edit by hand.",
        "",
        "/// Every field each model in this module declares: the class, the field,",
        "/// what it is annotated as, and whether a caller must supply it.",
        f"static DECLARED_FIELDS: [ModelFieldSpec; {len(rows)}] = [",
    ]
    for class_name, field, annotation, required in rows:
        lines.append(
            "    ModelFieldSpec {{ owner: {}, name: {}, annotation: {}, required: {} }},".format(
                rust_str(class_name),
                rust_str(field),
                rust_str(annotation),
                "true" if required else "false",
            )
        )
    lines.append("];")
    lines.append("")
    lines.append(END)
    return "\n".join(lines)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args(argv)
    for source, dest in TARGETS.items():
        rows = declared(UPSTREAM / "protocore" / source)
        block = render(rows)
        if not args.write:
            sys.stdout.write(block + "\n")
            continue
        target = REPO_ROOT / dest
        text = target.read_text(encoding="utf-8")
        start = text.index(BEGIN)
        stop = text.index(END) + len(END)
        target.write_text(text[:start] + block + text[stop:], encoding="utf-8")
        print(f"wrote {target} ({len(rows)} fields)", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
