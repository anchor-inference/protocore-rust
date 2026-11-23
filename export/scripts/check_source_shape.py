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
            # A dev-dependency on the crate itself (to build its own tests
            # with a feature) is not a crate above it.
            above = sorted(d["name"] for d in package["dependencies"]
                           if d["name"] in members and d["name"] != package["name"])
            if above:
                fail(name, f"the runtime crate depends on workspace crates above it: {above}")


CRATE_SRC = REPO_ROOT / "crates" / "protocore" / "src"
# Where the crate declares LoopConstants (the rc area's module, or its package).
RC_DECLARATION = ("contracts/runtime_constants.rs", "contracts/runtime_constants")
# The same floors as the pin's guard (tests/test_constant_readers.py): a scan
# that found nothing reads like a clean tree.
MIN_RC_FIELDS = 150
MIN_RC_READ_FIELDS = 100
# A read of the constants object in the crate: `rc.x`, `self.rc.x`, `run_rc.x`,
# `constants.x`, `runtime_constants.x`, `defaults.x`, `rc().x`, `.rc().x`.
RC_READ = re.compile(r"(?:\b(?:rc|_rc|[a-z0-9_]+_rc|constants|runtime_constants|defaults)\b|\brc\(\))\s*\.\s*([a-z_][a-z0-9_]*)\b")
RUST_STRING = re.compile(r'"([a-z][a-z0-9_]*)"')
PY_STRING = re.compile(r"""["']([a-z][a-z0-9_]*)["']""")
NATIVE_FRAGMENTS = REPO_ROOT / "export" / "facade" / "native.d"
FACADE = REPO_ROOT / "python"


def _pin_python_files() -> list[Path]:
    """The facade's files of the modules an area keeps as the pin's Python (``pin_python_modules``).

    The wheel ships them as they are, so the code that reads a constant there
    is the wheel's own, as the crate's is.
    """
    files: list[Path] = []
    for fragment in sorted(NATIVE_FRAGMENTS.glob("*.toml")):
        for qualname in tomllib.loads(fragment.read_text(encoding="utf-8")).get("pin_python_modules", []):
            base = FACADE.joinpath(*qualname.split("."))
            files.extend(f for f in (base.with_suffix(".py"), base / "__init__.py") if f.is_file())
    return files

pending: list[str] = []
# The pending notes that wait for other areas' ports, not the entry's own area.
pending_on_others: list[str] = []


def wait(check: str, message: str, *, on_others: bool = False) -> None:
    """Not a failure: the property waits for a port that has not landed.

    ``on_others``: what is missing is not the owning area's (the readers of
    a field live in the modules of other areas).
    """
    pending.append(f"{check}: {message}")
    if on_others:
        pending_on_others.append(pending[-1])


def _crate_rc_fields() -> list[str] | None:
    """The fields of the crate's LoopConstants, in declaration order; None when it is not declared."""
    for rel in RC_DECLARATION:
        root = CRATE_SRC / rel
        files = [root] if root.is_file() else sorted(root.rglob("*.rs")) if root.is_dir() else []
        for file in files:
            text = file.read_text(encoding="utf-8")
            match = re.search(r"pub struct LoopConstants\s*\{(.*?)\n\}", text, re.S)
            if match:
                return re.findall(r"^\s*pub\s+([a-z_][a-z0-9_]*)\s*:", match.group(1), re.M)
    return None


def _outside_declaration(file: Path) -> bool:
    rel = file.relative_to(CRATE_SRC).as_posix()
    return not any(rel == d or rel.startswith(d + "/") for d in RC_DECLARATION)


def _pin_module(rel: str):
    """A module of the pinned tests, loaded from the pinned checkout (read only)."""
    import importlib.util
    import types

    from _upstream import pinned_tree

    pin = pinned_tree()
    if "pytest" not in sys.modules:
        try:
            import pytest  # noqa: F401
        except ImportError:  # the decorators the guards use at import, as no-ops
            stub = types.ModuleType("pytest")
            identity = lambda *a, **k: (lambda f: f)  # noqa: E731
            stub.mark = types.SimpleNamespace(parametrize=identity)
            stub.fixture = identity
            sys.modules["pytest"] = stub
    spec = importlib.util.spec_from_file_location(f"_pin_{Path(rel).stem}", pin / rel)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)  # type: ignore[union-attr]
    return pin, module


def check_rc_readers() -> None:
    """tests/test_constant_readers.py: every field of the constants model has a reader in the core.

    The pin scans its own package text, so on the wheel it proves nothing
    about the wheel. The property for the wheel's core: every field of the
    crate's ``LoopConstants`` is read in ``crates/protocore/src`` outside the
    module that declares it - an access through the constants object
    (``RC_READ``) or the field's name as a string literal (a document key, a
    metadata key) - or in a module the wheel ships as the pin's Python
    (``pin_python_modules``, :func:`_pin_python_files`), except the fields of the pin's own ledger of host-owned
    constants (``tests/host_owned_constants.txt``), which the crate must not
    read either. The floors are the pin's. A field without a reader is
    pending while the modules that read it on the pin are not ported; it is
    a failure once nothing of the crate is left to port (the gate's DONE).
    """
    name = "rc_readers"
    fields = _crate_rc_fields()
    if fields is None:
        wait(name, "the crate does not declare LoopConstants yet")
        return
    if len(fields) < MIN_RC_FIELDS:
        fail(name, f"the crate's LoopConstants has {len(fields)} fields, fewer than {MIN_RC_FIELDS}")
    from _upstream import pinned_tree

    pin = pinned_tree()
    ledger_text = (pin / "tests" / "host_owned_constants.txt").read_text(encoding="utf-8")
    ledger = [line.strip() for line in ledger_text.split("\n") if line.strip() and not line.startswith("#")]
    declared = set(fields)
    read: dict[str, str] = {}
    for file in sorted(CRATE_SRC.rglob("*.rs")):
        if not _outside_declaration(file):
            continue
        text = file.read_text(encoding="utf-8")
        rel = "crates/protocore/src/" + file.relative_to(CRATE_SRC).as_posix()
        for pattern in (RC_READ, RUST_STRING):
            for match in pattern.finditer(text):
                if match.group(1) in declared:
                    read.setdefault(match.group(1), f"{rel}:{text.count(chr(10), 0, match.start()) + 1}")
    for file in _pin_python_files():
        text = file.read_text(encoding="utf-8")
        rel = file.relative_to(REPO_ROOT).as_posix()
        for pattern in (RC_READ, PY_STRING):
            for match in pattern.finditer(text):
                if match.group(1) in declared:
                    read.setdefault(match.group(1), f"{rel}:{text.count(chr(10), 0, match.start()) + 1}")
    for field in ledger:
        if field not in declared:
            fail(name, f"the pin's ledger names {field}, which the crate's LoopConstants does not declare")
        elif field in read:
            fail(name, f"{field} is host-owned on the pin (its ledger) but the crate reads it at {read[field]}")
    unread = [f for f in fields if f not in read and f not in ledger]
    if unread:
        wait(name, f"{len(unread)} of {len(fields)} fields have no reader in the crate yet "
                   f"(read: {len(read)}; first: {', '.join(unread[:6])})", on_others=True)
    elif len(read) < MIN_RC_READ_FIELDS:
        fail(name, f"only {len(read)} fields are read, fewer than {MIN_RC_READ_FIELDS}: the scan proves nothing")


def check_documented_constants() -> None:
    """tests/test_documented_constants.py: a name the docs present as a constant is declared.

    The pin compares its documentation with its own model's text. For the
    wheel: the same claims - the pin's ``_claims()`` over the pin's pages,
    less its ``NOT_A_CONSTANT`` - are all fields of the crate's
    ``LoopConstants``, the scan finds more than 40 claims, Russian pages and
    the architecture table included (the pin's floor), and every
    ``NOT_A_CONSTANT`` entry is still named by the pages.
    """
    name = "documented_constants"
    fields = _crate_rc_fields()
    if fields is None:
        wait(name, "the crate does not declare LoopConstants yet")
        return
    import os

    pin, module = _pin_module("tests/test_documented_constants.py")
    here = os.getcwd()
    os.chdir(pin)
    try:
        module._REPO_ROOT = pin
        claims = module._claims()
    finally:
        os.chdir(here)
    if len(claims) <= 40 or not any(r.startswith("docs/ru/") for r, _, _ in claims) \
            or not any(r == "docs/architecture.md" for r, _, _ in claims):
        fail(name, f"the documentation scan collapsed ({len(claims)} claims)")
    declared = set(fields)
    for relative, number, token in claims:
        if token not in declared and token not in module.NOT_A_CONSTANT:
            fail(name, f"{relative}:{number} names `{token}`, which the crate's LoopConstants does not declare")
    named = {token for _, _, token in claims}
    for token in module.NOT_A_CONSTANT:
        if token not in named:
            fail(name, f"NOT_A_CONSTANT keeps {token}, which no page names any more")
        elif token in declared:
            fail(name, f"NOT_A_CONSTANT says {token} is not a constant, but the crate declares it")


SUBSTITUTES = {"check_import_boundary": check_import_boundary, "check_rc_readers": check_rc_readers,
               "check_documented_constants": check_documented_constants}


def status(entries: list[dict]) -> dict[str, str]:
    """Per test file: ``clean`` (the substitute runs clean now: its nodes are
    excepted), ``waits-on-others`` (it runs, nothing fails, and all it waits
    for is other areas' ports), ``open`` (no substitute, or it waits for the
    owning area) or ``fails``. A Rust substitute is clean when its test
    exists (``cargo test`` runs it)."""
    out: dict[str, str] = {}
    for entry in entries:
        path = entry["upstream_test"]
        substitute = entry.get("native_substitute", "")
        script, _, function = substitute.partition("::")
        if script.endswith(".rs"):
            out[path] = "clean" if _rust_test_exists(substitute) else "fails"
            continue
        if not script.endswith("check_source_shape.py") or function not in SUBSTITUTES:
            out[path] = "open"
            continue
        before = (len(problems), len(pending), len(pending_on_others))
        SUBSTITUTES[function]()
        failed, waits = len(problems) > before[0], len(pending) - before[1]
        on_others = len(pending_on_others) - before[2]
        out[path] = ("fails" if failed else "clean" if not waits else
                     "waits-on-others" if waits == on_others else "open")
        del problems[before[0]:]
        del pending[before[1]:]
        del pending_on_others[before[2]:]
    return out


def answered(entries: list[dict]) -> set[str]:
    """The test files whose nodes are excepted now (``status`` is ``clean``)."""
    return {path for path, state in status(entries).items() if state == "clean"}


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
    open_entries = []
    for entry in entries:
        path = entry.get("upstream_test", "?")
        if not entry.get("tests"):
            fail(path, "an entry names test functions; whole files are not excepted")
        if entry.get("area") != owner.get(path):
            fail(path, f"area = {entry.get('area')!r}, but export/gate/subsets.d gives {owner.get(path)!r}")
        substitute = entry.get("native_substitute", "")
        if not substitute:
            open_entries.append(f"{path} ({entry.get('area')}, {len(entry.get('tests', []))} tests)")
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
    for line in open_entries:
        print(f"open  {line}: no substitute yet")
    for line in pending:
        print(f"wait  {line}")
    with_substitute = len(entries) - len(open_entries)
    print(f"source_shape: {len(entries)} test files, {sum(len(e.get('tests', [])) for e in entries)} test functions; "
          f"{with_substitute} with a substitute ({len(pending)} of their properties wait for a port), "
          f"{len(open_entries)} without; {len(problems)} problems")
    if problems:
        return 1
    return 3 if open_entries or pending else 0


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
