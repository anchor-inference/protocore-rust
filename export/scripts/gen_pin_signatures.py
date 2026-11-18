#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Write the pin's signatures of the callables the wheel cannot state itself.

An extension type or function has no Python signature of its own: a class
reads as ``(*args, **kwargs)``, a native coroutine function is not one for
``inspect.iscoroutinefunction`` (so ``mock.create_autospec`` makes a
``MagicMock`` of it). The extension fixes both when it loads
(``crates/protocore-py/src/surface/facade_signatures.rs``) from the table
this script writes: for every public callable of the pin whose wheel
counterpart reads as ``(*args, **kwargs)`` or lost its coroutine (or async
generator) nature, the pin's ``inspect.signature`` - parameter by parameter,
annotations as the pin states them, defaults as values when they are
literals and as their ``repr`` otherwise - and whether it is ``async``.

Nothing of the pin's code is copied: the table is what ``inspect`` reads
from the pin's objects.

    python3 export/scripts/gen_pin_signatures.py \\
        --reference-python target/gate/venv-reference/bin/python \\
        --wheel-python target/gate/venv-wheel/bin/python [--check]

``--check`` fails when the table on disk differs from the one the two
interpreters give.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
TABLES = REPO_ROOT / "crates" / "protocore-py" / "src" / "surface" / "facade_signatures"
#: The functions and methods, and the names of the classes: read when the
#: extension loads.
CALLABLES = TABLES / "callables.json"
#: The classes' rows: read on the first ``inspect.signature`` of a class.
CLASSES = TABLES / "classes.json"

# Run in each interpreter: every public callable of the package, by
# `module:attr.path`, with what `inspect` reads of it.
_SCAN = r'''
import ast, importlib, inspect, json, pkgutil, sys, warnings
warnings.simplefilter("ignore")
import protocore
detail = sys.argv[1] == "detail"
WANTED = set(sys.argv[2:])
import re
#: An object's address in a repr (` at 0x7f...`): not the same in two processes.
ADDRESS = re.compile(r" at 0x[0-9a-f]+")
mods = ["protocore"] + sorted(m.name for m in pkgutil.walk_packages(protocore.__path__, "protocore."))
out = {}

def literal(value):
    # A function of another package as a default (`sleep=asyncio.sleep`):
    # named, so the wheel binds the object itself. One of the core's own is
    # the wheel's object of that name, which reads otherwise: its text is
    # kept (without the address, which differs between processes).
    module, qualname = getattr(value, "__module__", None), getattr(value, "__qualname__", None)
    if (callable(value) and not isinstance(value, type) and module and qualname and "<" not in qualname
            and module.partition(".")[0] != "protocore"):
        try:
            found = importlib.import_module(module)
            for part in qualname.split("."):
                found = getattr(found, part)
        except Exception:
            found = None
        if found is value:
            return ["ref", f"{module}:{qualname}"]
    text = ADDRESS.sub("", repr(value))
    try:
        back = ast.literal_eval(text)
    except Exception:
        return ["repr", text]
    if type(back) is type(value) and back == value:
        return ["lit", text]
    return ["repr", text]

def annotation(value):
    if value is inspect.Parameter.empty:
        return None
    if isinstance(value, str):
        return ["str", value]
    return ["obj", inspect.formatannotation(value)]

def describe(obj):
    # What the extension put in place from the table reads as the pin's:
    # the scan of the wheel reports it as needing the table still.
    if getattr(obj, "__protocore_pin_signature__", False) or (
        isinstance(obj, type) and type(vars(obj).get("__signature__")).__name__ == "_ClassSignature"
    ):
        return {"sig": "(*args, **kwargs)", "co": False, "ag": False}
    try:
        sig = inspect.signature(obj)
    except Exception as exc:
        return {"sig": "!" + type(exc).__name__}
    row = {"sig": ADDRESS.sub("", str(sig)),
           "co": inspect.iscoroutinefunction(obj), "ag": inspect.isasyncgenfunction(obj)}
    if detail:
        row["params"] = [
            [p.name, int(p.kind), annotation(p.annotation),
             None if p.default is inspect.Parameter.empty else literal(p.default)]
            for p in sig.parameters.values()
        ]
        row["ret"] = annotation(sig.return_annotation)
    return row

def unbuilt(value):
    try:
        return type(value).__name__ == "_Unbuilt"
    except BaseException:
        return True

for mn in mods:
    if mn.startswith(("protocore._", "protocore.native")) or "._rs" in mn:
        continue
    try:
        m = importlib.import_module(mn)
    except BaseException:
        continue
    for name, value in list(vars(m).items()):
        if name.startswith("_") or unbuilt(value):
            continue
        try:
            if getattr(value, "__module__", None) != mn or not callable(value):
                continue
        except BaseException:
            continue
        if isinstance(value, type):
            out[f"{mn}:{name}"] = {"kind": "class", **describe(value)}
            prefix = f"{mn}:{name}."
            members = (list(vars(value)) if detail
                       else [k[len(prefix):] for k in WANTED if k.startswith(prefix)])
            for member in members:
                if member.startswith("_") and member != "__call__":
                    continue
                key = prefix + member
                try:
                    raw = inspect.getattr_static(value, member)
                except AttributeError:
                    continue
                if unbuilt(raw):
                    continue
                kind = ("static" if isinstance(raw, staticmethod)
                        else "classmethod" if isinstance(raw, classmethod) else "method")
                target = raw.__func__ if kind != "method" else raw
                if not callable(target) or isinstance(target, type) or isinstance(raw, property):
                    continue
                out[key] = {"kind": kind, **describe(target)}
        else:
            out[f"{mn}:{name}"] = {"kind": "function", **describe(value)}
json.dump(out, sys.stdout, sort_keys=True)
'''

STAR = {"(*args, **kwargs)", "(*_args, **_kwargs)", "(self, /, *args, **kwargs)", "(self, /, *_args, **_kwargs)"}


def _scan(python: str, mode: str, members: list[str]) -> dict:
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
    env.pop("PYTHONPATH", None)
    proc = subprocess.run([python, "-P", "-c", _SCAN, mode, *members], capture_output=True, text=True,
                          env=env, cwd="/", check=False)
    if proc.returncode != 0:
        raise SystemExit(f"{python}: scan failed:\n{proc.stderr[-3000:]}")
    return json.loads(proc.stdout)


def build(reference: str, wheel: str) -> dict:
    pin = _scan(reference, "detail", [])
    members = [key for key, row in pin.items() if row["kind"] != "class" and row["kind"] != "function"]
    built = _scan(wheel, "brief", members)
    table = {}
    for key, row in sorted(pin.items()):
        theirs = built.get(key)
        if theirs is None or row["sig"].startswith("!"):
            continue
        lost_async = (row["co"] and not theirs.get("co")) or (row["ag"] and not theirs.get("ag"))
        starred = theirs.get("sig") in STAR and row["sig"] not in STAR
        if not (lost_async or starred):
            continue
        table[key] = {
            "kind": row["kind"],
            "async": "co" if row["co"] else "ag" if row["ag"] else None,
            "params": row["params"],
            "ret": row["ret"],
            "sig": row["sig"],
        }
    return table


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--reference-python", required=True)
    parser.add_argument("--wheel-python", required=True)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    table = build(args.reference_python, args.wheel_python)
    classes = {key: row for key, row in table.items() if row["kind"] == "class"}
    callables = {key: row for key, row in table.items() if row["kind"] != "class"}
    texts = {
        CALLABLES: json.dumps({"callables": callables, "class_keys": sorted(classes)},
                              indent=1, sort_keys=True, ensure_ascii=False) + "\n",
        CLASSES: json.dumps(classes, separators=(",", ":"), sort_keys=True, ensure_ascii=False) + "\n",
    }
    if args.check:
        stale = [path for path, text in texts.items()
                 if not path.exists() or path.read_text(encoding="utf-8") != text]
        for path in stale:
            print(f"{path.relative_to(REPO_ROOT)} is stale: run {Path(__file__).name} again", file=sys.stderr)
        if stale:
            return 1
        print(f"{len(table)} signatures, tables current")
        return 0
    TABLES.mkdir(parents=True, exist_ok=True)
    for path, text in texts.items():
        path.write_text(text, encoding="utf-8")
    kinds: dict[str, int] = {}
    for row in table.values():
        label = row["kind"] + ("/" + row["async"] if row["async"] else "")
        kinds[label] = kinds.get(label, 0) + 1
    print(f"wrote {len(table)} signatures to {TABLES.relative_to(REPO_ROOT)}: {kinds}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
