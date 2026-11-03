#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Every patch the pinned tests make, and whether the wheel can honour it.

A test of the pin that replaces something with ``monkeypatch.setattr`` /
``monkeypatch.delattr``, ``unittest.mock.patch`` / ``patch.object`` or an
assignment to an attribute of an imported ``protocore`` module or class
changes what Python code calls. Native code does not look the name up again,
so on the wheel the patch is honoured only when the turn reaches the patched
object through Python. Each target falls in one class:

* ``port`` (a) - an object the turn reaches through a port, a seam or a host
  attribute: an attribute of an instance the test holds (``engine``,
  ``engine.context_manager``, ``run.tools``), and the clock (``time.time``,
  ``time.monotonic``, ``<module>.time``), which the binding reads through
  Python. No exception is needed;
* ``native`` (b) - a function, class or module reference of a module the
  extension translates (kind ``native`` or ``hybrid`` in
  ``export/SOURCE_MAP.toml``), which the native turn calls directly: the
  patch is invisible to it. Every node that makes such a patch needs a
  native exception (``export/gate/native_exceptions.d/<area>.toml``) with a
  native substitute;
* ``other`` (c) - nothing of the turn: the standard library, the tests' own
  modules, a facade module that stays Python (``shim``).

A patch made in a fixture counts for the tests of the file that request it
(every test of the file for ``autouse``); one made in a helper, for the tests
of the file that call the helper. Node counts are after parametrization,
from ``pytest --collect-only`` in the reference venv.

    scan_monkeypatch.py --write   # rescan the pin, write export/gate/monkeypatch.toml
    scan_monkeypatch.py --check   # the committed file is the scan of the pin; every
                                  # class (b) node is excepted: exit 0; a class (b)
                                  # node not excepted while its target is still a
                                  # stand-in (the module is not ported yet): exit 3;
                                  # a class (b) node not excepted whose target the
                                  # extension builds, or a stale file: exit 1

The ceiling of native exceptions (1 % of the nodes after parametrization) is
printed against the number of class (b) nodes.
"""
from __future__ import annotations

import argparse
import ast
import subprocess
import sys
import tomllib
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
from _subsets import load as load_subsets  # noqa: E402
from _upstream import pinned_tree  # noqa: E402

OUT = REPO_ROOT / "export" / "gate" / "monkeypatch.toml"
SOURCE_MAP = REPO_ROOT / "export" / "SOURCE_MAP.toml"
NATIVE_D = REPO_ROOT / "export" / "facade" / "native.d"
REFERENCE_PY = REPO_ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"
# Native exceptions may cover at most this share of the nodes.
EXCEPTION_CEILING_SHARE = 0.01
# The clock the binding reads through Python (PyClock): patching it reaches the turn.
CLOCK_ATTRS = {"time", "monotonic", "perf_counter", "time_ns", "monotonic_ns"}
TRANSLATED_KINDS = {"native", "hybrid"}


@dataclass
class Site:
    file: str
    line: int
    how: str  # monkeypatch.setattr, mock.patch, assignment, ...
    target: str  # the patched name as resolved, or the expression
    klass: str  # port | native | other
    why: str
    scope: str  # test:<name> | fixture:<name> | helper:<name> | module
    nodes: list[str] = field(default_factory=list)


def _modules(pin: Path) -> dict[str, Path]:
    out = {}
    for path in (pin / "protocore").rglob("*.py"):
        rel = path.relative_to(pin).with_suffix("")
        parts = list(rel.parts)
        if parts[-1] == "__init__":
            parts.pop()
        out[".".join(parts)] = path
    return out


def _kinds() -> dict[str, tuple[str, str]]:
    data = tomllib.loads(SOURCE_MAP.read_text(encoding="utf-8"))
    out = {}
    for entry in data["files"]:
        src = entry["src"]
        if src.endswith(".py"):
            out[src[:-3].replace("/", ".").removesuffix(".__init__")] = (entry["kind"], entry.get("area", "?"))
    return out


def _built_names() -> set[str]:
    names: set[str] = set()
    for path in NATIVE_D.glob("*.toml"):
        names.update(tomllib.loads(path.read_text(encoding="utf-8")).get("names", []))
    return names


class _Module:
    """What one module of the pin binds at top level: definitions and imports."""

    def __init__(self, path: Path) -> None:
        tree = ast.parse(path.read_text(encoding="utf-8"))
        self.defs: dict[str, str] = {}
        self.imports: dict[str, str] = {}
        for node in tree.body:
            if isinstance(node, ast.ClassDef):
                self.defs[node.name] = "class"
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                self.defs[node.name] = "function"
            elif isinstance(node, (ast.Assign, ast.AnnAssign)):
                for target in node.targets if isinstance(node, ast.Assign) else [node.target]:
                    if isinstance(target, ast.Name):
                        self.defs[target.id] = "value"
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    self.imports[alias.asname or alias.name.split(".")[0]] = alias.name if alias.asname else alias.name.split(".")[0]
            elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
                for alias in node.names:
                    self.imports[alias.asname or alias.name] = f"{node.module}.{alias.name}"


def _imports_of(tree: ast.Module) -> dict[str, str]:
    out: dict[str, str] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                out[alias.asname or alias.name.split(".")[0]] = alias.name if alias.asname else alias.name.split(".")[0]
        elif isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
            for alias in node.names:
                out[alias.asname or alias.name] = f"{node.module}.{alias.name}"
    return out


def _dotted(expr: ast.expr) -> list[str] | None:
    parts = []
    while isinstance(expr, ast.Attribute):
        parts.append(expr.attr)
        expr = expr.value
    if isinstance(expr, ast.Name):
        parts.append(expr.id)
        return parts[::-1]
    return None


class Classifier:
    def __init__(self, pin: Path) -> None:
        self.paths = _modules(pin)
        self.kinds = _kinds()
        self._cache: dict[str, _Module] = {}

    def module(self, name: str) -> _Module | None:
        if name not in self.paths:
            return None
        if name not in self._cache:
            self._cache[name] = _Module(self.paths[name])
        return self._cache[name]

    def classify(self, dotted: str) -> tuple[str, str, str]:
        """(class, why, target) for a fully dotted patched name."""
        parts = dotted.split(".")
        if parts[0] != "protocore":
            if parts[0] == "time" and len(parts) == 2 and parts[1] in CLOCK_ATTRS:
                return "port", "the clock: the binding reads it through Python (PyClock)", dotted
            if parts[0] == "tests" or parts[0].startswith("test_"):
                return "other", "the tests' own code", dotted
            return "other", f"{parts[0]} is not protocore", dotted
        cut = max(i for i in range(1, len(parts) + 1) if ".".join(parts[:i]) in self.paths or i == 1)
        module_name = ".".join(parts[:cut])
        rest = parts[cut:]
        kind, area = self.kinds.get(module_name, ("?", "?"))
        if not rest:
            return "other", f"the module {module_name} itself", dotted
        if kind not in TRANSLATED_KINDS:
            return "other", f"{module_name} is a {kind} module: it stays Python and sees the patch", dotted
        mod = self.module(module_name)
        first = rest[0]
        if mod is not None and first in mod.imports and first not in mod.defs:
            bound = mod.imports[first]
            if bound.split(".")[0] == "time" and (len(rest) == 1 or rest[1] in CLOCK_ATTRS):
                return "port", f"{module_name}'s clock: the binding reads it through Python (PyClock)", dotted
            return ("native", f"{module_name} ({kind}, area {area}) calls {bound} directly; native code does not "
                    f"look {first} up in the module", dotted)
        what = mod.defs.get(first, "name") if mod is not None else "name"
        if what == "class" and len(rest) > 1:
            return ("native", f"a method of {module_name}.{first} ({kind}, area {area}): the native class does "
                    "not dispatch through the Python attribute", dotted)
        return "native", f"a {what} of {module_name} ({kind}, area {area}) the native code calls directly", dotted


def _str(node: ast.expr) -> str | None:
    return node.value if isinstance(node, ast.Constant) and isinstance(node.value, str) else None


def _enclosing(tree: ast.Module) -> dict[int, ast.AST]:
    """id(node) -> the innermost top-level or class-level function around it."""
    owner: dict[int, ast.AST] = {}

    def visit(node: ast.AST, current: ast.AST | None) -> None:
        for child in ast.iter_child_nodes(node):
            here = current
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) and current is None:
                here = child
            owner[id(child)] = here  # type: ignore[assignment]
            visit(child, here)

    visit(tree, None)
    return owner


def _is_fixture(fn: ast.AST) -> tuple[bool, bool]:
    for deco in getattr(fn, "decorator_list", []):
        target = deco.func if isinstance(deco, ast.Call) else deco
        if (_dotted(target) or [""])[-1] == "fixture":
            autouse = isinstance(deco, ast.Call) and any(
                k.arg == "autouse" and isinstance(k.value, ast.Constant) and k.value.value for k in deco.keywords)
            return True, autouse
    return False, False


def _functions(tree: ast.Module) -> list[tuple[str, ast.AST]]:
    """(qualified test name as pytest spells it, function) for top-level and class-level functions."""
    out = []
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            out.append((node.name, node))
        elif isinstance(node, ast.ClassDef):
            for item in node.body:
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    out.append((f"{node.name}::{item.name}", item))
    return out


def _names_used(fn: ast.AST) -> set[str]:
    used = {n.id for n in ast.walk(fn) if isinstance(n, ast.Name)}
    used |= {n.attr for n in ast.walk(fn) if isinstance(n, ast.Attribute)}
    args = getattr(fn, "args", None)
    if args is not None:
        used |= {a.arg for a in args.args + args.kwonlyargs}
    return used


def _tests_reaching(tree: ast.Module, fn: ast.AST) -> tuple[str, list[str]]:
    """The scope of a patch made in ``fn`` and the test functions it reaches."""
    funcs = _functions(tree)
    name = getattr(fn, "name", "")
    is_fixture, autouse = _is_fixture(fn)
    tests = [(q, f) for q, f in funcs if q.rsplit("::", 1)[-1].startswith("test")]
    if name.startswith("test") and not is_fixture:
        quals = [q for q, f in funcs if f is fn]
        return f"test:{name}", quals
    if is_fixture and autouse:
        return f"fixture:{name} (autouse)", [q for q, _ in tests]
    # A fixture or a helper: the tests that name it, directly or through
    # other fixtures and helpers of the file.
    reach = {name}
    changed = True
    by_name = {getattr(f, "name", ""): f for _, f in funcs}
    while changed:
        changed = False
        for other, f in by_name.items():
            if other not in reach and not other.startswith("test") and _names_used(f) & reach:
                reach.add(other)
                changed = True
    hit = [q for q, f in tests if _names_used(f) & reach]
    return (f"fixture:{name}" if is_fixture else f"helper:{name}"), hit


def scan(pin: Path) -> list[Site]:
    classifier = Classifier(pin)
    sites: list[Site] = []
    for path in sorted((pin / "tests").rglob("*.py")):
        rel = path.relative_to(pin).as_posix()
        tree = ast.parse(path.read_text(encoding="utf-8"))
        imports = _imports_of(tree)
        owner = _enclosing(tree)
        module_name = rel[:-3].replace("/", ".")

        def resolve(expr: ast.expr) -> str | None:
            parts = _dotted(expr)
            if parts is None or parts[0] not in imports:
                return None
            return ".".join([imports[parts[0]], *parts[1:]])

        found: list[tuple[ast.AST, str, str, str | None]] = []  # node, how, dotted-or-expr, resolved
        for node in ast.walk(tree):
            if isinstance(node, ast.Call):
                func = _dotted(node.func) or []
                tail = ".".join(func[-2:]) if len(func) >= 2 else (func[0] if func else "")
                how = None
                if tail in ("monkeypatch.setattr", "monkeypatch.delattr"):
                    how = tail
                elif func[-1:] == ["patch"] or tail == "patch.object":
                    how = "mock." + (tail if tail == "patch.object" else "patch")
                elif func[-1:] in (["setattr"], ["delattr"]) and len(func) == 1 and node.args:
                    how = f"builtins.{func[0]}"
                if how is None or not node.args:
                    continue
                first = node.args[0]
                text = _str(first)
                if text is None and isinstance(first, ast.BinOp) and _dotted(first.left) == ["__name__"]:
                    found.append((node, how, module_name + (_str(first.right) or ""), module_name + (_str(first.right) or "")))
                    continue
                # The dotted form: monkeypatch.setattr("m.x", value), monkeypatch.delattr("m.x"), mock.patch("m.x").
                dotted_form = {"monkeypatch.setattr": 2, "monkeypatch.delattr": 1, "mock.patch": 99}
                if text is not None and len(node.args) <= dotted_form.get(how, 0):
                    found.append((node, how, text, text))
                    continue
                attr = _str(node.args[1]) if len(node.args) > 1 else None
                base = resolve(first)
                expr = ast.unparse(first)
                if attr is None and len(node.args) > 1:
                    attr_shown = f"<{ast.unparse(node.args[1])}>"
                    found.append((node, how, f"{expr}.{attr_shown}", None))
                    continue
                found.append((node, how, f"{expr}.{attr}" if attr else expr, f"{base}.{attr}" if base and attr else None))
            elif isinstance(node, (ast.Assign, ast.AugAssign)):
                targets = node.targets if isinstance(node, ast.Assign) else [node.target]
                for target in targets:
                    if isinstance(target, ast.Attribute):
                        base = resolve(target.value)
                        if base and base.startswith("protocore"):
                            found.append((node, "assignment", ast.unparse(target), f"{base}.{target.attr}"))
        for node, how, shown, resolved in found:
            fn = owner.get(id(node))
            if resolved is None:
                klass, why, target = ("port", "an attribute of an object the test holds: a port, a seam or a host "
                                      "attribute the turn reaches through Python", shown)
            elif resolved.startswith(module_name) or resolved.split(".")[0] == "tests":
                klass, why, target = "other", "the tests' own code", resolved
            else:
                klass, why, target = classifier.classify(resolved)
            if fn is None:
                scope, quals = "module", [q for q, _ in _functions(tree) if q.rsplit("::", 1)[-1].startswith("test")]
            else:
                scope, quals = _tests_reaching(tree, fn)
            sites.append(Site(rel, node.lineno, how, target, klass, why, scope, [f"{rel}::{q}" for q in quals]))
    return sites


def _collect(pin: Path, files: list[str]) -> dict[str, list[str]]:
    """test function id (``file::[Class::]name``) -> node ids, from the reference venv."""
    if not files:
        return {}
    if not REFERENCE_PY.exists():
        # The runner's reference venv (it rebuilds it on its own run).
        import tomllib as _t

        from run_upstream_tests import ENV_FILE, _make_venv

        _make_venv(REFERENCE_PY.parents[1], _t.loads(ENV_FILE.read_text(encoding="utf-8"))["python"], ["-e", str(pin)])
    out = subprocess.run([str(REFERENCE_PY), "-m", "pytest", "--collect-only", "-q", "-p", "no:cacheprovider",
                          "--no-cov", *files], cwd=str(pin), capture_output=True, text=True,
                         env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"})
    by_function: dict[str, list[str]] = defaultdict(list)
    for line in out.stdout.splitlines():
        if "::" in line and not line.startswith(" "):
            by_function[line.split("[", 1)[0]].append(line.strip())
    if not by_function:
        raise SystemExit(f"pytest --collect-only collected nothing:\n{out.stdout[-2000:]}\n{out.stderr[-2000:]}")
    return by_function


def _render(sites: list[Site], total_nodes: int) -> str:
    native_nodes = sorted({n for s in sites if s.klass == "native" for n in s.nodes})
    lines = [
        "# Generated by export/scripts/scan_monkeypatch.py --write; do not edit by hand.",
        "# Every patch the pinned tests make, by class: port (a) - the turn reaches the target",
        "# through Python, no exception needed; native (b) - the native turn calls the target",
        "# directly, every node needs a native exception; other (c) - nothing of the turn.",
        "",
        f"total_nodes = {total_nodes}",
        f"native_nodes = {len(native_nodes)}",
        f"exception_ceiling = {int(total_nodes * EXCEPTION_CEILING_SHARE)}",
        f"sites = {{ port = {sum(s.klass == 'port' for s in sites)}, native = {sum(s.klass == 'native' for s in sites)}, "
        f"other = {sum(s.klass == 'other' for s in sites)} }}",
        "",
    ]
    for s in sorted(sites, key=lambda s: ({"native": 0, "port": 1, "other": 2}[s.klass], s.file, s.line)):
        lines += [
            "[[site]]",
            f'class = "{s.klass}"',
            f'at = "{s.file}:{s.line}"',
            f'how = "{s.how}"',
            f"target = {_toml_str(s.target)}",
            f"why = {_toml_str(s.why)}",
            f'scope = {_toml_str(s.scope)}',
            "nodes = [" + "".join(f"\n    {_toml_str(n)}," for n in s.nodes) + ("\n]" if s.nodes else "]"),
            "",
        ]
    return "\n".join(lines)


def _toml_str(text: str) -> str:
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def _scan_with_nodes(pin: Path) -> tuple[list[Site], int]:
    sites = scan(pin)
    by_function = _collect(pin, ["tests"])
    total = sum(len(v) for v in by_function.values())
    for s in sites:
        s.nodes = sorted({n for q in s.nodes for n in by_function.get(q, [])})
    return sites, total


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    pin = pinned_tree()
    sites, total = _scan_with_nodes(pin)
    text = _render(sites, total)
    if args.write:
        OUT.write_text(text, encoding="utf-8")
    elif not OUT.exists() or OUT.read_text(encoding="utf-8") != text:
        print(f"FAIL  {OUT.relative_to(REPO_ROOT)} is not the scan of the pin: run scan_monkeypatch.py --write")
        return 1
    exceptions = load_subsets(pin).exceptions
    built = _built_names()
    pending: dict[str, list[str]] = defaultdict(list)
    broken: dict[str, list[str]] = defaultdict(list)
    for s in sites:
        if s.klass != "native":
            continue
        open_nodes = [n for n in s.nodes if n not in exceptions]
        if not open_nodes:
            continue
        # The target is built when the extension builds the name it patches
        # (the first name below its module).
        target_built = any(s.target == name or s.target.startswith(name + ".") for name in built)
        (broken if target_built else pending)[f"{s.file}:{s.line} {s.target}"] += open_nodes
    native_nodes = sorted({n for s in sites if s.klass == "native" for n in s.nodes})
    ceiling = int(total * EXCEPTION_CEILING_SHARE)
    for where, nodes in sorted(broken.items()):
        print(f"FAIL  {where}: the target is built and {len(nodes)} nodes patch it without a native exception")
    for where, nodes in sorted(pending.items()):
        print(f"open  {where}: {len(nodes)} nodes need a native exception when the target is ported")
    counts = {k: sum(s.klass == k for s in sites) for k in ("port", "native", "other")}
    print(f"monkeypatch: {len(sites)} patch sites (port={counts['port']} native={counts['native']} "
          f"other={counts['other']}); class (b) nodes {len(native_nodes)} of {total} "
          f"(ceiling {ceiling}{', OVER' if len(native_nodes) > ceiling else ''}); "
          f"not excepted: {len({n for v in broken.values() for n in v})} nodes on built targets, "
          f"{len({n for v in pending.values() for n in v})} nodes pending a port")
    # Over the ceiling is printed, not failed: these are the nodes that would
    # need an exception, an upper bound until the areas write their exceptions.
    if broken:
        return 1
    return 3 if pending else 0


if __name__ == "__main__":
    raise SystemExit(main())
