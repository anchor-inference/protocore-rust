#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The upstream tests that read source rather than behaviour, and what answers them.

Some tests of the pin do not exercise the runtime: they read the package's
own text - walk an import graph, a constructor's assignments, the
documentation of the constants, the index of the checkout. On the wheel such
a test reads the pinned checkout or the facade's generated ``.py`` files and
passes whatever the extension does, so its pass says nothing (the gate counts
it ``source_shape``, not ``passed``).

Which nodes those are is measured, not guessed: on the reference run the gate
plugin watches what each node opens and runs (the same audit hook as on the
wheel) and keeps it as ``reference_source_reads``. This script turns that into
``export/source_shape_exceptions.toml`` - one entry per test file, the test
functions, what they read, the area that owns the file - and keeps, per
file, the ``reason`` and ``native_substitute`` written by hand. A
substitute asserts on the wheel or on this tree the property the test
asserted on text: a function of this script (``check_source_shape.py::<fn>``)
or a Rust test (``crates/<crate>/tests/<file>.rs::<fn>``).

    check_source_shape.py --write   # rescan from the last whole reference run
                                    # (target/upstream-gate/reference-cache.json)
    check_source_shape.py --check   # the file parses, every entry names its tests
                                    # and area; every substitute exists and the
                                    # ones of this script pass: exit 0; some entry
                                    # has no substitute yet: exit 3; anything
                                    # else: exit 1

Whether the file still matches the reference is checked by the runner on
every whole run (the reference's reads are fresh there).
"""
from __future__ import annotations

import argparse
import ast
import json
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

EXCEPTIONS = REPO_ROOT / "export" / "source_shape_exceptions.toml"
REFERENCE_CACHE = REPO_ROOT / "target" / "upstream-gate" / "reference-cache.json"
# The core's own package: the facade, as tracked in this tree.
FACADE = "python/protocore"
# Below this many tracked facade modules a clean import sweep proves nothing
# (the pin's own floor for its package, tests/test_core_import_boundary.py).
MIN_FACADE_MODULES = 60
UPWARD_PREFIX = "protocore_"
DEFAULT_REASON = "reads the package's own text on the reference; to be answered by a substitute"

problems: list[str] = []


def fail(check: str, message: str) -> None:
    problems.append(f"{check}: {message}")


# ---------------------------------------------------------------------------
# Substitutes
# ---------------------------------------------------------------------------


def check_import_boundary() -> None:
    """tests/test_core_import_boundary.py: the core imports nothing above it.

    The pin walks its tracked ``protocore/*.py`` for imports of a
    ``protocore_*`` package. On the wheel the core is the runtime crate and
    the facade: the facade's tracked modules (at least as many as the pin's
    floor) import no ``protocore_*`` package, and the runtime crate depends
    on no other crate of the workspace (``cargo metadata``; ``scripts/gate.sh``
    also checks it has neither pyo3 nor reqwest).
    """
    name = "import_boundary"
    listing = subprocess.run(["git", "-C", str(REPO_ROOT), "ls-files", "-z", "--", f"{FACADE}/*.py"],
                             capture_output=True, check=False)
    if listing.returncode != 0:
        fail(name, "git ls-files failed: the sweep needs the index")
        return
    files = [p for p in listing.stdout.decode().split("\0") if p]
    if len(files) < MIN_FACADE_MODULES:
        fail(name, f"only {len(files)} tracked facade modules, fewer than {MIN_FACADE_MODULES}: the sweep proves nothing")
    for rel in files:
        tree = ast.parse((REPO_ROOT / rel).read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            tops = []
            if isinstance(node, ast.Import):
                tops = [a.name.split(".")[0] for a in node.names]
            elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
                tops = [node.module.split(".")[0]]
            for top in tops:
                if top.startswith(UPWARD_PREFIX):
                    fail(name, f"{rel}:{node.lineno} imports {top}")
    cargo = shutil.which("cargo") or shutil.which("cargo", path=str(Path.home() / ".cargo" / "bin"))
    if cargo is None:
        fail(name, "cargo is not on PATH")
        return
    meta = subprocess.run([cargo, "metadata", "--format-version", "1", "--no-deps"], cwd=REPO_ROOT,
                          capture_output=True, text=True, check=False)
    if meta.returncode != 0:
        fail(name, f"cargo metadata failed: {meta.stderr.strip()[:200]}")
        return
    packages = json.loads(meta.stdout)["packages"]
    members = {p["name"] for p in packages}
    for package in packages:
        if package["name"] == "protocore":
            above = sorted(d["name"] for d in package["dependencies"] if d["name"] in members)
            if above:
                fail(name, f"the runtime crate depends on workspace crates above it: {above}")


SUBSTITUTES = {"check_import_boundary": check_import_boundary}


# ---------------------------------------------------------------------------
# The exceptions file
# ---------------------------------------------------------------------------


def _toml_str(text: str) -> str:
    if "\n" in text:
        return '"""' + text.replace("\\", "\\\\").replace('"""', '\\"\\"\\"') + '"""'
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def load() -> list[dict]:
    if not EXCEPTIONS.exists():
        return []
    return tomllib.loads(EXCEPTIONS.read_text(encoding="utf-8")).get("exceptions", [])


def node_function(nodeid: str) -> tuple[str, str]:
    """(test file, test function as pytest spells it without parameters)."""
    path, _, rest = nodeid.partition("::")
    return path, rest.split("[", 1)[0]


def named_nodes(entries: list[dict], nodeids) -> dict[str, dict]:
    """Every node id of ``nodeids`` an entry names (a function stands for all its parametrizations)."""
    by_function = {(e["upstream_test"], t): e for e in entries for t in e.get("tests", [])}
    return {n: by_function[node_function(n)] for n in nodeids if node_function(n) in by_function}


def _short(read: str) -> str:
    """A read as the file names it: the path or the git command, without this machine's paths."""
    if read.startswith("ran git"):
        return "ran git " + " ".join(w for w in read.split()[2:] if not w.startswith("/"))[:60]
    return read.split(": ", 1)[-1]


def render(reads: dict[str, list[str]], owner: dict[str, str], previous: list[dict]) -> str:
    keep = {e["upstream_test"]: e for e in previous}
    by_file: dict[str, dict] = {}
    for nodeid, what in sorted(reads.items()):
        path, function = node_function(nodeid)
        entry = by_file.setdefault(path, {"tests": [], "reads": []})
        if function not in entry["tests"]:
            entry["tests"].append(function)
        for read in what:
            short = _short(read)
            if short not in entry["reads"]:
                entry["reads"].append(short)
    lines = [
        "# Upstream tests that read source shape - an import graph, a constructor's",
        "# assignments, documentation, the checkout's index - rather than behaviour.",
        "# On the wheel such a pass says nothing, so the gate counts it source_shape.",
        "#",
        "# Generated by export/scripts/check_source_shape.py --write from the reference",
        "# run's own reads (the gate plugin's audit hook): `upstream_test`, `area`,",
        "# `tests` and `reads` are rewritten on every rescan; `reason` and",
        "# `native_substitute` are written by hand and kept. A substitute asserts the",
        "# same property on the wheel or this tree: check_source_shape.py::<fn> or",
        "# crates/<crate>/tests/<file>.rs::<fn>. An empty substitute is pending: the",
        "# area that owns the file writes it, and until then its nodes are not excepted.",
        "",
    ]
    for path in sorted(by_file):
        entry, old = by_file[path], keep.get(path, {})
        lines += [
            "[[exceptions]]",
            f"upstream_test = {_toml_str(path)}",
            f"area = {_toml_str(owner.get(path, '?'))}",
            "tests = [" + "".join(f"\n    {_toml_str(t)}," for t in entry["tests"]) + "\n]",
            "reads = [" + "".join(f"\n    {_toml_str(r)}," for r in entry["reads"][:6]) + "\n]",
            f"reason = {_toml_str(old.get('reason', DEFAULT_REASON))}",
            f"native_substitute = {_toml_str(old.get('native_substitute', ''))}",
            "",
        ]
    return "\n".join(lines)


def _rust_test_exists(spec: str) -> bool:
    path, _, function = spec.partition("::")
    file = REPO_ROOT / path
    return file.is_file() and re.search(rf"\bfn\s+{re.escape(function)}\s*\(", file.read_text(encoding="utf-8")) is not None


def check(entries: list[dict], owner: dict[str, str]) -> int:
    pending = []
    for entry in entries:
        path = entry.get("upstream_test", "?")
        if not entry.get("tests"):
            fail(path, "an entry names test functions; whole files are not excepted")
        if entry.get("area") != owner.get(path):
            fail(path, f"area = {entry.get('area')!r}, but export/gate/subsets.d gives {owner.get(path)!r}")
        substitute = entry.get("native_substitute", "")
        if not substitute:
            pending.append(f"{path} ({entry.get('area')}, {len(entry.get('tests', []))} tests)")
            continue
        script, _, function = substitute.partition("::")
        if script.endswith("check_source_shape.py"):
            if function not in SUBSTITUTES:
                fail(path, f"no substitute {function} in this script")
            else:
                SUBSTITUTES[function]()
        elif script.endswith(".rs"):
            if not _rust_test_exists(substitute):
                fail(path, f"no Rust test {substitute}")
        else:
            fail(path, f"a substitute is check_source_shape.py::<fn> or crates/…/tests/<file>.rs::<fn>, not {substitute!r}")
    for line in problems:
        print(f"FAIL  {line}")
    for line in pending:
        print(f"open  {line}: no substitute yet")
    answered = len(entries) - len(pending)
    print(f"source_shape: {len(entries)} test files, {sum(len(e.get('tests', [])) for e in entries)} test functions; "
          f"{answered} answered by a substitute, {len(pending)} pending; {len(problems)} problems")
    if problems:
        return 1
    return 3 if pending else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    from _subsets import load as load_subsets

    owner = load_subsets().owner
    if args.write:
        if not REFERENCE_CACHE.exists():
            raise SystemExit(f"{REFERENCE_CACHE.relative_to(REPO_ROOT)} is missing: run scripts/gate.sh first "
                             "(the reads come from the whole reference run)")
        summary = json.loads(REFERENCE_CACHE.read_text(encoding="utf-8"))["summary"]
        if "reference_source_reads" not in summary:
            raise SystemExit("the cached reference run predates the reads: run scripts/gate.sh again")
        EXCEPTIONS.write_text(render(summary["reference_source_reads"], owner, load()), encoding="utf-8")
        print(f"wrote {EXCEPTIONS.relative_to(REPO_ROOT)}: {len(summary['reference_source_reads'])} nodes")
        return 0
    return check(load(), owner)


if __name__ == "__main__":
    raise SystemExit(main())
