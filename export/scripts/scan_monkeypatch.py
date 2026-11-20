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
  ``run.tools``), and the clock (``time.time``, ``time.monotonic``,
  ``<module>.time``) in a test that only drives a turn, which the binding
  reads through Python. No exception is needed;
* ``refused`` - a patch the binding sees and refuses loudly: a method of
  ``engine.context_manager`` replaced on the instance (``__setattr__`` of an
  engine's manager raises ``UnbuiltError``, as does an engine handed a manager
  that already carries a replaced method). The patching test stops on
  ``UnbuiltError``, which the gate counts as ``stub`` and never as a silent
  pass; nothing is open. The scan believes this only while the binding's source
  still holds the refusal (``REFUSAL_SOURCE``: the ``engine_held`` flag, the
  ``UnbuiltError`` and a method of that name on the native class); a method
  the native class lacks stays ``host``. A node with a refused site stops there,
  before its turn runs, whatever else it patches, so it is not a ``host`` node
  either (the seam sites of such a node stay in the file, as ``host`` sites).
  ``test_context_manager_engine_held.py`` runs it;
* ``host`` - a patch the binding does not see although the test holds the
  object: the compaction seams ``engine.needs_compaction`` /
  ``needs_emergency_compaction`` (the native turn does not read them), a method
  of ``engine.context_manager`` the native manager does not have, and the clock
  in a test that calls ``resume_from_snapshot`` (the native resume reads the
  engine's own ``Clock``, not the ``time`` module). Not accounted for: each node
  needs the binding to watch the patch (and ``UNWATCHED_ENGINE_ATTRS`` below to
  lose the entry) or a native exception with a substitute;
* ``port`` also covers a name of a translated module that the binding itself
  looks up through Python at the moment it builds (``HONOURED``): the patch
  reaches the build. The scan believes this only while the binding's source
  still carries the lookup AND a binding test that replaces the name and counts
  the replacement's calls is still defined; ``check_honoured.py`` shows the
  scan goes red when either is gone;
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
                                  # extension builds, or a stale file: exit 1;
                                  # a ``host`` node not excepted: exit 3 (RED); a
                                  # ``refused`` node is neither open nor counted
                                  # against the ceiling

The ceiling of native exceptions (1 % of the nodes after parametrization) is
printed against the number of class (b) and ``host`` nodes.
"""
from __future__ import annotations

import argparse
import ast
import re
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
# Instance patches the binding does not see. A name leaves this table when the
# binding watches the patch (a ``__setattr__`` that raises ``UnbuiltError`` or
# forwards it), not when a test happens to pass.
# The engine's seams the native turn calls on the instance when the host set
# them (``EngineHost::call_attr_truthy`` in the binding's host): reached, while
# the host's source carries the call.
ENGINE_HOST_SOURCE = REPO_ROOT / "crates" / "protocore-py" / "src" / "engine" / "host.rs"
_CALLED_SEAMS = {"needs_compaction", "needs_emergency_compaction"}


def _unwatched_engine_attrs() -> set[str]:
    if ENGINE_HOST_SOURCE.exists() and "fn call_attr_truthy" in ENGINE_HOST_SOURCE.read_text(encoding="utf-8"):
        return set()
    return set(_CALLED_SEAMS)


UNWATCHED_ENGINE_ATTRS = _unwatched_engine_attrs()
# ``<holder>.context_manager.<method>`` for a method of the pin's ContextManager.
CONTEXT_MANAGER_FILE = ("protocore", "runtime", "context", "manager.py")
RESUME_ENTRY = "resume_from_snapshot"
# Where an engine's manager refuses a replaced method (``__setattr__`` over ``engine_held``).
REFUSAL_SOURCE = REPO_ROOT / "crates" / "protocore-py" / "src" / "bind" / "context_manager" / "manager.rs"
HOST_PASS_SOURCE = REPO_ROOT / "crates" / "protocore-py" / "src" / "bind" / "context_manager" / "host_pass.rs"

# Names of a translated module the binding reads through Python when it builds, so a
# patch of the name reaches the build. A target is honoured only when ALL of these hold,
# each checked here on every run:
#   1. the binding's source still carries the lookup (``needle``: the call that reads the
#      attribute off the module at the moment of the build);
#   2. a binding test that replaces the name and counts the replacement's calls is still
#      defined (``proof``: file and test function), so the claim is held by a test that
#      fails when the lookup is not made;
#   3. ``check_honoured.py`` shows the scan goes red (class ``native``) when either of the
#      two is taken away.
# target -> (binding source, needle, proof file, proof test, why)
BIND_TOOLS = REPO_ROOT / "crates" / "protocore-py" / "src" / "bind" / "tools"
BIND_TESTS = REPO_ROOT / "crates" / "protocore-py" / "tests"
_BUILDERS = BIND_TESTS / "test_tools_registry_builders.py"
_REGISTRY_WHY = "the registry reads the name off the module when its cache misses and builds through the class it finds"
BIND_CONTEXT = REPO_ROOT / "crates" / "protocore-py" / "src" / "bind" / "context.rs"
BIND_REPLACED = REPO_ROOT / "crates" / "protocore-py" / "src" / "bind" / "context_manager" / "replaced.rs"
_TIER_PROOF = BIND_TESTS / "test_context_manager_replaced_tiers.py"
_TIER_WHY = ("the manager's pass reads the tier off its module at every call (Replaced::read) and calls what it "
             "finds; a turn's pass goes through the engine's manager while a tier is replaced")
_NAMES_PROOF = BIND_TESTS / "test_ctx_replaced_names.py"
_NAMES_WHY = "the pass reads tool_names_by_call_id off its module and asks what it finds once, with the history"
HONOURED: dict[str, tuple[Path, str, Path, str, str]] = {
    "protocore.runtime.context.manager.run_tier1_truncation": (
        BIND_REPLACED, '"run_tier1_truncation",', _TIER_PROOF,
        "test_a_replaced_tier_that_raises_is_a_tier_that_failed", _TIER_WHY),
    "protocore.runtime.context.manager.run_tier2_summarisation": (
        BIND_REPLACED, '"run_tier2_summarisation",', BIND_TESTS / "test_ctx_host_seams_turn.py",
        "test_a_replaced_summariser_tier_is_called_with_the_pins_keywords", _TIER_WHY),
    "protocore.runtime.context.manager.run_tier3_fold": (
        BIND_REPLACED, '"run_tier3_fold",', BIND_TESTS / "test_ctx_host_seams_turn.py",
        "test_a_replaced_fold_is_called_with_the_pins_keywords", _TIER_WHY),
    "protocore.runtime.context.manager.run_floor": (
        BIND_REPLACED, '"run_floor",', _TIER_PROOF,
        "test_the_floor_is_called_with_the_history_and_the_constants_positionally", _TIER_WHY),
    "protocore.runtime.context.compaction.tool_names_by_call_id": (
        BIND_CONTEXT, 'facade_attr(py, module, "tool_names_by_call_id")', _NAMES_PROOF,
        "test_tier_one_uses_the_names_of_a_replaced_lookup", _NAMES_WHY),
    "protocore.runtime.result_eviction.tool_names_by_call_id": (
        BIND_CONTEXT, 'facade_attr(py, module, "tool_names_by_call_id")', _NAMES_PROOF,
        "test_eviction_uses_the_names_of_a_replaced_lookup", _NAMES_WHY),
    "protocore.runtime.request_budget.estimate_request_prompt_tokens": (
        ENGINE_HOST_SOURCE, '"estimate_request_prompt_tokens",',
        BIND_TESTS / "test_ctx_host_seams_turn.py",
        "test_a_replaced_request_estimate_sizes_the_turns_request",
        "the turn asks the module's estimate_request_prompt_tokens when the host replaced it (settled when the "
        "turn opens) and sizes the request on its answer; the module's own fit reads it at every call"),
    "protocore.runtime.correctness_bind.fire_lifecycle": (
        ENGINE_HOST_SOURCE, '"fire_lifecycle",',
        BIND_TESTS / "test_ctx_host_seams_turn.py",
        "test_a_replaced_fire_lifecycle_is_the_turns_coordinate",
        "the turn fires its lifecycle coordinates through the module's fire_lifecycle when the host replaced it "
        "(settled when the turn opens)"),
    "protocore.runtime.tool_registry.AnalyzedCatalogue": (
        BIND_TOOLS / "registry.rs", 'replaced(py, "AnalyzedCatalogue"',
        _BUILDERS, "test_an_index_is_built_again_only_after_the_catalogue_changes", _REGISTRY_WHY),
    "protocore.runtime.tool_registry.ToolIndex": (
        BIND_TOOLS / "registry.rs", 'replaced(py, "ToolIndex"',
        _BUILDERS, "test_an_index_is_built_again_only_after_the_catalogue_changes", _REGISTRY_WHY),
    "protocore.runtime.tool_retrieval.Lexicon.from_translations": (
        BIND_TOOLS / "retrieval.rs", "from_translations_untouched",
        _BUILDERS, "test_the_bundled_lexicon_is_built_once_for_every_registry",
        "the bundled lexicon is built as Lexicon.from_translations(<the bundled translations>) through the "
        "attribute the class holds when it is missing, once for every registry"),
    "protocore.runtime.tool_surface.estimate_tokens": (
        BIND_TOOLS / "surface.rs", 'facade_attr(py, MODULE, "estimate_tokens")',
        BIND_TESTS / "test_tools_surface_estimate.py",
        "test_a_replaced_estimator_is_called_once_per_definition_of_a_new_digest",
        "tool_surface_tokens reads the name off the module when a digest has to be costed and calls what "
        "it finds for every definition"),
    "protocore.runtime.query_engine.asyncio.to_thread": (
        REPO_ROOT / "crates" / "protocore-py" / "src" / "engine" / "wrapper.py",
        "await asyncio.to_thread(self.snapshot)",
        BIND_TESTS / "test_engine_surface_snapshot_offload.py",
        "test_a_replaced_to_thread_serialises_the_persisted_snapshot",
        "_persist_snapshot is Python in the facade module and calls asyncio.to_thread through the "
        "module's asyncio when it runs"),
}


# The resume reads the host's clock: ``resume_from_snapshot`` sets the engine's clock to
# the host's (PyClock) before it re-anchors, so a test that patches ``time`` and resumes
# reaches the native resume. Believed only while the binding's source carries the switch
# (``needle``) and the binding test that patches the clock around a resume is defined;
# ``check_honoured.py`` shows the scan goes red without either.
# (binding source, needle, proof file, proof test)
RESUME_HOST_CLOCK: tuple[Path, str, Path, str] = (
    REPO_ROOT / "crates" / "protocore-py" / "src" / "bind" / "resume" / "engine_methods.rs",
    ".set_clock(Box::new(crate::rt::py_clock::PyClock::new(",
    BIND_TESTS / "test_resume_host_clock.py",
    "test_the_resume_re_anchors_on_the_hosts_clock",
)


def _resume_reads_host_clock(claim: tuple[Path, str, Path, str] | None = None) -> bool:
    """Whether the native resume reads the clock a test patched (see ``RESUME_HOST_CLOCK``)."""
    source, needle, proof, test = RESUME_HOST_CLOCK if claim is None else claim
    if not source.exists() or needle not in source.read_text(encoding="utf-8"):
        return False
    return proof.exists() and re.search(
        rf"^(async )?def {re.escape(test)}\(", proof.read_text(encoding="utf-8"), re.M
    ) is not None


def _honoured(dotted: str, table: dict[str, tuple[Path, str, Path, str, str]] | None = None) -> str | None:
    """Why the binding sees a patch of ``dotted``, or None when it does not (or no longer does)."""
    found = (HONOURED if table is None else table).get(dotted)
    if found is None:
        return None
    source, needle, proof, test, why = found
    if not source.exists() or needle not in source.read_text(encoding="utf-8"):
        return None
    if not proof.exists() or not re.search(rf"^(?:async )?def {re.escape(test)}\(", proof.read_text(encoding="utf-8"), re.M):
        return None
    return why


@dataclass
class Site:
    file: str
    line: int
    how: str  # monkeypatch.setattr, mock.patch, assignment, ...
    target: str  # the patched name as resolved, or the expression
    klass: str  # port | host | native | other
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
        honoured = _honoured(dotted)
        if honoured is not None:
            return "port", f"{module_name} ({kind}, area {area}): {honoured}", dotted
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


def _context_manager_methods(pin: Path) -> set[str]:
    tree = ast.parse(pin.joinpath(*CONTEXT_MANAGER_FILE).read_text(encoding="utf-8"))
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == "ContextManager":
            return {item.name for item in node.body if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef))}
    raise SystemExit("ContextManager is not in the pin's runtime/context/manager.py")


def _native_manager_methods() -> set[str] | None:
    """The method names of the native ``ContextManager`` that an engine's manager refuses to have replaced.

    None when the refusal is not in the binding's source (no ``engine_held``
    flag, no ``__setattr__`` over it, no ``UnbuiltError``): the scan then
    believes no refusal. The names are those of the ``#[pymethods]`` block of
    ``PyContextManager`` (up to the next ``#[pyclass``).
    """
    if not REFUSAL_SOURCE.exists():
        return None
    text = REFUSAL_SOURCE.read_text(encoding="utf-8")
    if "engine_held" not in text or "fn __setattr__" not in text or "UnbuiltError" not in text:
        return None
    start = text.find("#[pymethods]")
    end = text.find("#[pyclass(", start)
    if start < 0:
        return None
    block = text[start:end if end > 0 else len(text)]
    return set(re.findall(r"\bfn ([A-Za-z_][A-Za-z0-9_]*)", block)) - _hosted_manager_methods()


def _hosted_manager_methods() -> set[str]:
    """The manager's methods a turn calls on the engine's manager object when the host replaced them.

    The names of ``HOSTED_METHODS`` in the binding's source (the turn's
    compaction through the host's manager, ``bind/context_manager/host_pass.rs``)
    and the name of ``HOST_BUILT`` (the round's context built by the host's
    ``build_context``): a patch of one is reached, not refused. Empty when the
    constant is gone.
    """
    if not REFUSAL_SOURCE.exists():
        return set()
    text = REFUSAL_SOURCE.read_text(encoding="utf-8")
    found = re.search(r"HOSTED_METHODS: \[&str; \d+\] =\s*\[([^\]]*)\]", text)
    if found is None or not HOST_PASS_SOURCE.exists():
        return set()
    names = set(re.findall(r'"([A-Za-z_]+)"', found.group(1)))
    built = re.search(r'HOST_BUILT: &str = "([A-Za-z_]+)";', text)
    if built is not None:
        names.add(built.group(1))
    return names


def _unwatched_instance(parts: list[str], methods: set[str], refused: set[str] | None = None) -> tuple[str, bool] | None:
    """(why, refused loudly) for a patch of ``parts`` (an instance path) the binding does not honour, or None."""
    if len(parts) >= 3 and parts[-2] == "context_manager" and parts[-1] in _hosted_manager_methods():
        return None
    if len(parts) >= 3 and parts[-2] == "context_manager" and parts[-1] in methods:
        if refused is not None and parts[-1] in refused:
            return ("a method of the instance's context_manager: the crate's manager runs its own pass, so an "
                    "engine's manager refuses the replacement with UnbuiltError (the binding's __setattr__)", True)
        return ("a method of the instance's context_manager the native manager does not have: the crate's manager "
                "runs its own pass and never looks the name up in the instance dict", False)
    if len(parts) == 2 and parts[-1] in UNWATCHED_ENGINE_ATTRS:
        return (f"the seam {parts[-1]}: the native turn decides compaction itself and never reads the engine's "
                "attribute", False)
    return None


def _reaches_name(tree: ast.Module, fn: ast.AST, wanted: str) -> bool:
    """Does ``fn`` (or a helper of the file it names) use the name ``wanted``?"""
    by_name = {getattr(f, "name", ""): f for _, f in _functions(tree)}
    seen: set[int] = set()
    todo = [fn]
    while todo:
        current = todo.pop()
        used = _names_used(current)
        if wanted in used:
            return True
        for name in used:
            helper = by_name.get(name)
            if helper is not None and not name.startswith("test") and id(helper) not in seen:
                seen.add(id(helper))
                todo.append(helper)
    return False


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
    cm_methods = _context_manager_methods(pin)
    refused_methods = _native_manager_methods()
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
                        elif base is None and _unwatched_instance(_dotted(target) or [], cm_methods, refused_methods):
                            # ``engine.context_manager.run_compaction = fake``: a patch by assignment.
                            found.append((node, "assignment", ast.unparse(target), None))
        for node, how, shown, resolved in found:
            fn = owner.get(id(node))
            if resolved is None:
                unwatched = _unwatched_instance(shown.replace("<", "").replace(">", "").split("."), cm_methods,
                                                refused_methods)
                if unwatched is not None and unwatched[1]:
                    klass, why, target = "refused", unwatched[0], shown
                elif unwatched is not None:
                    klass, why, target = "host", f"{unwatched[0]}; the binding does not watch the patch", shown
                else:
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
            if klass == "port" and "clock" in why and not _resume_reads_host_clock():
                # The binding reads the clock through Python while it drives a
                # turn; a resume that reads the engine's own Clock does not.
                functions = dict(_functions(tree))
                resumes = [q for q in quals if q in functions and _reaches_name(tree, functions[q], RESUME_ENTRY)]
                if resumes:
                    sites.append(Site(rel, node.lineno, how, target, "host",
                                      "the clock in a test that resumes a snapshot: the native resume reads the "
                                      "engine's own Clock (SystemClock), not the time module; the binding does "
                                      "not watch the patch", scope, [f"{rel}::{q}" for q in resumes]))
                    quals = [q for q in quals if q not in resumes]
                    if not quals:
                        continue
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
    refused_nodes = sorted({n for s in sites if s.klass == "refused" for n in s.nodes})
    host_nodes = sorted({n for s in sites if s.klass == "host" for n in s.nodes} - set(refused_nodes))
    lines = [
        "# Generated by export/scripts/scan_monkeypatch.py --write; do not edit by hand.",
        "# Every patch the pinned tests make, by class: port (a) - the turn reaches the target",
        "# through Python, no exception needed; host - the test holds the object but the binding",
        "# does not see the patch (an instance's context_manager, the compaction seams, the clock",
        "# on resume), every node needs the binding to watch it or a native exception; refused -",
        "# an engine's manager refuses the replaced method with UnbuiltError, the node stops loudly;",
        "# native (b) -",
        "# the native turn calls the target directly, every node needs a native exception;",
        "# other (c) - nothing of the turn.",
        "",
        f"total_nodes = {total_nodes}",
        f"native_nodes = {len(native_nodes)}",
        f"host_nodes = {len(host_nodes)}",
        f"refused_nodes = {len(refused_nodes)}",
        f"exception_ceiling = {int(total_nodes * EXCEPTION_CEILING_SHARE)}",
        f"sites = {{ port = {sum(s.klass == 'port' for s in sites)}, host = {sum(s.klass == 'host' for s in sites)}, refused = {sum(s.klass == 'refused' for s in sites)}, native = {sum(s.klass == 'native' for s in sites)}, "
        f"other = {sum(s.klass == 'other' for s in sites)} }}",
        "",
    ]
    for s in sorted(sites, key=lambda s: ({"native": 0, "host": 1, "refused": 2, "port": 3, "other": 4}[s.klass], s.file, s.line)):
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
    unseen: dict[str, list[str]] = defaultdict(list)
    refused_nodes = sorted({n for s in sites if s.klass == "refused" for n in s.nodes})
    for s in sites:
        if s.klass == "host":
            # A node that also replaces a method of an engine's manager stops there, before the turn
            # runs, whatever else it patches: the loud refusal is its verdict.
            open_nodes = [n for n in s.nodes if n not in exceptions and n not in refused_nodes]
            if open_nodes:
                unseen[f"{s.file}:{s.line} {s.target}"] += open_nodes
            continue
        if s.klass != "native":
            continue
        open_nodes = [n for n in s.nodes if n not in exceptions]
        if not open_nodes:
            continue
        # The target is built when the extension builds the name it patches
        # (the first name below its module).
        # A target of HONOURED was built by the binding for this very purpose: when the scan
        # no longer honours it, the nodes are failing, not waiting for a port.
        target_built = s.target in HONOURED or any(s.target == name or s.target.startswith(name + ".") for name in built)
        (broken if target_built else pending)[f"{s.file}:{s.line} {s.target}"] += open_nodes
    native_nodes = sorted({n for s in sites if s.klass == "native" for n in s.nodes})
    host_nodes = sorted({n for s in sites if s.klass == "host" for n in s.nodes} - set(refused_nodes))
    needing = sorted(set(native_nodes) | set(host_nodes))
    ceiling = int(total * EXCEPTION_CEILING_SHARE)
    for where, nodes in sorted(broken.items()):
        print(f"FAIL  {where}: the target is built and {len(nodes)} nodes patch it without a native exception")
    for where, nodes in sorted(pending.items()):
        print(f"open  {where}: {len(nodes)} nodes need a native exception when the target is ported")
    for where, nodes in sorted(unseen.items()):
        print(f"open  {where}: {len(nodes)} nodes patch what the binding does not see; the binding must watch the "
              "patch or each node needs a native exception")
    counts = {k: sum(s.klass == k for s in sites) for k in ("port", "host", "refused", "native", "other")}
    print(f"monkeypatch: {len(sites)} patch sites (port={counts['port']} host={counts['host']} "
          f"refused={counts['refused']} ({len(refused_nodes)} nodes stop on UnbuiltError) "
          f"native={counts['native']} other={counts['other']}); class (b) nodes {len(native_nodes)} and host nodes "
          f"{len(host_nodes)} of {total} (together {len(needing)}, ceiling {ceiling}"
          f"{', OVER' if len(needing) > ceiling else ''}); "
          f"not excepted: {len({n for v in broken.values() for n in v})} nodes on built targets, "
          f"{len({n for v in pending.values() for n in v})} nodes pending a port, "
          f"{len({n for v in unseen.values() for n in v})} host nodes")
    # Over the ceiling is printed, not failed: these are the nodes that would
    # need an exception, an upper bound until the areas write their exceptions.
    if broken:
        return 1
    return 3 if pending or unseen else 0


if __name__ == "__main__":
    raise SystemExit(main())
