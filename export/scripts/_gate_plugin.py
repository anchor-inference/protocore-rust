# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""pytest plugin for run_upstream_tests.py: per-node outcomes, and which package ran.

The runner names a JSON spec in ``PROTOCORE_GATE_SPEC``:

* ``mode`` — ``reference`` (the pinned package) or ``wheel`` (the built wheel);
* ``summary`` — where to write the result;
* ``site_packages`` / ``pinned_root`` (wheel mode) — where ``protocore`` must
  and must not come from.

In wheel mode the plugin imports ``protocore`` as it loads, before pytest puts
the upstream root on ``sys.path`` for the test packages, so the package comes
from the wheel and the tests from the pinned checkout. At the start and at the
end of the session it checks that ``protocore`` is the wheel's and that no
``protocore.*`` module was loaded from the pinned tree.

Every collected node gets one outcome: ``passed``, ``failed``, ``error``,
``skipped``, ``xfailed``, ``xpassed``, ``stub`` or ``spawned_python``.

``stub`` is an exception whose chain of causes holds
``protocore._rs.UnbuiltError``, raised in setup, call or teardown, or a pass
that did not run on built code. A pass is not one (``stub_reasons`` names
why) when, between the start of its setup and the end of its teardown:

* the extension's count of stand-in uses (``unbuilt_hits``: a hash lookup, a
  dunder read, an ``UnbuiltError`` that ``pytest.raises(Exception)`` or an
  ``except Exception`` swallowed) moved, less the hits the import of facade
  modules made (that is the import's, whichever node happens to import first);
* code the node ran - the test, its fixtures and helpers, the facade's
  verbatim modules - loaded a stand-in, a value holding one, or a value a
  module computed from one at import (``x is not None`` on a stand-in moves
  no counter); see ``_gate_child.Reach``;
* a parameter or a fixture value it received holds a stand-in;
* a fixture of a wider scope it uses was set up while a stand-in was used
  or reached (the setup ran in an earlier node; its value is shared);
* its test file, or a ``conftest.py`` above it, used a stand-in while it was
  imported (``CASES = {STAND_IN: 1}`` hashes one at collection);
* a Python it started used or reached a stand-in (its report says so).

A failure or error with one of those is listed in ``touched_stub``; a pass
turned ``stub`` in ``passed_touching_stub``.

``spawned_python`` is a pass that started a Python interpreter (seen by an
audit hook: ``subprocess.Popen`` of a ``python*`` or of ``sys.executable``,
``os.posix_spawn``, ``os.exec*``, ``os.fork``) and holds fewer reports from
children than interpreters it started: what the child did with stand-ins is
unknown, so the pass says nothing. Every interpreter of the wheel venv
writes a report at exit (``_gate_child.py``, installed there by the runner),
whatever environment the test gave it, and refuses ``protocore`` from
anywhere but the wheel.

A file or directory that fails to collect is recorded with whether its error
is an ``UnbuiltError``. ``params`` records, per parametrized node, its
function and the index of each parameter value, so the runner can match a
node pytest named after a stand-in with the reference's node.

A pass that says nothing about the wheel's code is ``source_shape``: during
the node, or while its module was collected, the test itself read the
sources of the pinned checkout (anything there outside ``tests/``), read a
``.py``/``.pyi`` file of the installed facade, or ran ``git``. Such a test
inspects text - an import graph, a constructor's assignments, the pin's
documentation - and the facade's text is generated from the pin's, so it
passes whatever the extension does. The reads are seen through an audit hook
(``open`` and ``subprocess.Popen``); a read counts only when the first frame
outside the standard library that asked for it is in the pinned ``tests/``
tree, so imports, the source lines of a traceback, a log record or a
warning, and the package's own reads of its data do not count. A read made
while a test file is collected, or made by a helper module of the tests on
behalf of a test file (a scanner that may keep its result for the next
test), marks every pass of that file. The reasons are listed in
``source_reads``.
"""
from __future__ import annotations

import json
import os
import sys
import sysconfig
from pathlib import Path

import pytest

_SPEC_ENV = "PROTOCORE_GATE_SPEC"


def _spec() -> dict:
    path = os.environ.get(_SPEC_ENV)
    if not path:
        return {"mode": "reference", "summary": None}
    return json.loads(Path(path).read_text(encoding="utf-8"))


_SPEC = _spec()
_WHEEL = _SPEC.get("mode") == "wheel"
_REACH = None
_CHILD_DIR: Path | None = None
_EARLY_PROBLEMS: list[str] = []
if _WHEEL:
    try:
        import _protocore_gate_child as _child  # imported at start-up by the venv's .pth
    except ImportError:
        _child = None
    if _child is not None:
        _REACH = _child.become_runner()
        if _REACH is not None:
            _CHILD_DIR = Path(_child._CONFIG["report_dir"])
    if _REACH is None:
        _EARLY_PROBLEMS.append("the gate's child hook is not active in this interpreter (no .pth or no pointer file)")
    import protocore  # noqa: F401  (from the wheel, before the upstream root is on sys.path)
    import protocore._rs as _rs
else:
    _rs = None

_OUTCOMES: dict[str, str] = {}
_TOUCHED: set[str] = set()
_PASSED_TOUCHING: set[str] = set()
_COLLECT_ERRORS: dict[str, dict] = {}
_PROBLEMS: list[str] = list(_EARLY_PROBLEMS)
_REASONS: dict[str, list[str]] = {}  # node -> why it did not run on built code
_SPAWNED: dict[str, list[str]] = {}  # node -> interpreters started without a report back
_COLLECT_TAINT: dict[str, list[str]] = {}  # test file or directory -> stand-ins used while importing it
_FIXTURE_TAINT: dict[int, tuple[str, list[str]]] = {}  # id(FixtureDef) -> (name, why)
_PARAMS: dict[str, dict] = {}
_SPAWNS = [0]  # Python interpreters started so far
# node id or test file -> what the test read of the sources
_SOURCE_READS: dict[str, list[str]] = {}
_COLLECT_READS: dict[str, list[str]] = {}  # test file -> reads that mark all its passes
_SOURCE_SHAPE: dict[str, list[str]] = {}
_CURRENT: list[str] = []  # the node running, or the test file being collected


class _SourceReads:
    """Audit hook that notes which test read the pin's or the facade's sources."""

    def __init__(self, pinned_root: Path, site_packages: Path) -> None:
        self.pinned = str(pinned_root) + os.sep
        self.tests = str(pinned_root / "tests") + os.sep
        self.facade = str(site_packages / "protocore") + os.sep
        self.stdlib = tuple(
            str(Path(p).resolve()) + os.sep for p in {sysconfig.get_paths()["stdlib"], sysconfig.get_paths()["platstdlib"]}
        )
        self.active = True

    def _what(self, event: str, args: tuple) -> str | None:
        if event == "open":
            raw = args[0]
            if isinstance(raw, int) or raw is None:
                return None
            try:
                path = os.path.realpath(os.fsdecode(raw))
            except (TypeError, ValueError):
                return None
            if path.startswith(self.pinned) and not path.startswith(self.tests):
                return "read " + path[len(self.pinned):]
            if path.startswith(self.facade) and path.endswith((".py", ".pyi")):
                return "read facade " + path[len(self.facade):]
            return None
        if event == "subprocess.Popen":
            argv = args[1]
            first = argv if isinstance(argv, (str, bytes)) else (argv[0] if argv else args[0])
            name = os.path.basename(os.fsdecode(first or b"")).split()[0] if first else ""
            if name == "git":
                return "ran " + (" ".join(map(os.fsdecode, argv)) if not isinstance(argv, (str, bytes)) else os.fsdecode(argv))[:120]
        return None

    def _asking_test_file(self) -> str | None:
        """The file of the pinned tests that asked for the read, if one did."""
        # 0 is this method, 1 the hook, 2 the code that opened or spawned.
        frame = sys._getframe(2)
        while frame is not None:
            name = frame.f_code.co_filename
            if name.startswith("<frozen importlib"):
                return None
            if name.startswith("<frozen ") or name.startswith(self.stdlib):
                module = frame.f_globals.get("__name__", "")
                if module.startswith(("traceback", "logging", "warnings")):
                    return None
                frame = frame.f_back
                continue
            return name[len(self.tests) - len("tests/"):] if name.startswith(self.tests) else None
        return None

    def __call__(self, event: str, args: tuple) -> None:
        if event in _SPAWN_EVENTS:
            if _spawns_python(event, args):
                _SPAWNS[0] += 1
            if event != "subprocess.Popen":
                return
        if event != "open" and event != "subprocess.Popen":
            return
        if not self.active or not _CURRENT:
            return
        what = self._what(event, args)
        if what is None:
            return
        asker = self._asking_test_file()
        if asker is None:
            return
        key = _CURRENT[-1]
        test_file = key.removeprefix("file:").split("::", 1)[0]
        if key.startswith("file:"):
            target, key, what = _COLLECT_READS, test_file, f"while collecting: {what}"
        elif asker != test_file:
            target, key, what = _COLLECT_READS, test_file, f"{asker}: {what}"
        else:
            target = _SOURCE_READS
        reads = target.setdefault(key, [])
        if what not in reads and len(reads) < 5:
            reads.append(what)


_SPAWN_EVENTS = frozenset({"subprocess.Popen", "os.posix_spawn", "os.exec", "os.fork", "os.forkpty", "os.spawn"})


def _spawns_python(event: str, args: tuple) -> bool:
    """Whether the process an audit event starts is a Python interpreter."""
    if event in ("os.fork", "os.forkpty"):
        return True  # the child is this interpreter
    try:
        if event == "subprocess.Popen":
            executable, argv = args[0], args[1]
        elif event == "os.spawn":
            executable, argv = args[1], args[2]
        else:
            executable, argv = args[0], args[1]
        if isinstance(argv, (str, bytes)):
            argv = os.fsdecode(argv).split()
        argv = [os.fsdecode(a) for a in (argv or [])]
        names = [os.fsdecode(executable)] if executable else []
        names += argv[:1]
        if argv and os.path.basename(argv[0]) == "env":
            names += [a for a in argv[1:] if "=" not in a and not a.startswith("-")][:1]
    except (TypeError, ValueError, IndexError):
        return True  # cannot tell: count it, a missing report then says so
    me = os.path.realpath(sys.executable)
    for name in names:
        base = os.path.basename(name)
        if base.startswith("python") and base[6:].replace(".", "").isdigit() or base == "python":
            return True
        if os.sep in name and os.path.realpath(name) == me:
            return True
    return False


def _is_unbuilt(exc: BaseException | None) -> bool:
    seen: set[int] = set()
    stack = [exc]
    while stack:
        current = stack.pop()
        if current is None or id(current) in seen:
            continue
        seen.add(id(current))
        if type(current).__name__ == "UnbuiltError" and type(current).__module__ == "protocore._rs":
            return True
        stack.append(current.__cause__)
        stack.append(current.__context__)
        if isinstance(current, BaseExceptionGroup):
            stack.extend(current.exceptions)
    return False


def _check_loaded(when: str) -> None:
    if not _WHEEL:
        return
    site = Path(_SPEC["site_packages"]).resolve()
    pinned = Path(_SPEC["pinned_root"]).resolve()
    package = Path(sys.modules["protocore"].__file__).resolve()
    if not package.is_relative_to(site):
        _PROBLEMS.append(f"{when}: protocore is {package}, not the wheel's in {site}")
    for name, module in list(sys.modules.items()):
        if name != "protocore" and not name.startswith("protocore."):
            continue
        file = getattr(module, "__file__", None)
        if file and Path(file).resolve().is_relative_to(pinned):
            _PROBLEMS.append(f"{when}: {name} was loaded from the pinned tree ({file})")


def pytest_sessionstart(session: pytest.Session) -> None:
    _check_loaded("session start")


if _WHEEL:
    sys.addaudithook(_SourceReads(Path(_SPEC["pinned_root"]).resolve(), Path(_SPEC["site_packages"]).resolve()))


class _Window:
    """What happened between two points: stand-in hits less the import base,
    reaches, Pythons started and the reports they wrote back."""

    def __init__(self) -> None:
        self.hits = _rs.unbuilt_hits()
        self.imports = _REACH.import_hits if _REACH is not None else 0
        self.spawns = _SPAWNS[0]
        if _REACH is not None:
            _REACH.window()

    def close(self, module_code_only: bool = False) -> dict:
        """``module_code_only``: leave the hits out (a collection window: pytest
        itself reads attributes of every name a test module binds, so what the
        module's own code did is counted per file by ``Reach.module_hits``)."""
        if module_code_only:
            own = 0
        else:
            own = (_rs.unbuilt_hits() - self.hits) - ((_REACH.import_hits if _REACH is not None else 0) - self.imports)
        reached = _REACH.settle() if _REACH is not None else []
        children = _child_reports()
        spawned = _SPAWNS[0] - self.spawns
        return {"own_hits": own, "reached": reached, "children": children, "spawned": spawned}


def _child_reports() -> list[dict]:
    if _CHILD_DIR is None or not _CHILD_DIR.is_dir():
        return []
    found = []
    for path in sorted(_CHILD_DIR.glob("*.json")):
        try:
            found.append(json.loads(path.read_text(encoding="utf-8")))
        except (OSError, ValueError):
            continue
        path.unlink(missing_ok=True)
    return found


def _why(seen: dict) -> list[str]:
    """Why a window did not run on built code; empty when it did."""
    why: list[str] = []
    if seen["own_hits"] > 0:
        why.append(f"used a stand-in {seen['own_hits']} times")
    why += [f"reached {line}" for line in seen["reached"][:5]]
    for child in seen["children"]:
        own = child.get("hits", 0) - child.get("import_hits", 0)
        if own > 0:
            why.append(f"python {child.get('argv', [])[:2]} used a stand-in {own} times")
        why += [f"python {child.get('argv', [])[:2]} reached {line}" for line in child.get("reached", [])[:3]]
    return why


_COLLECTING: list[tuple[str, _Window | None]] = []


def pytest_collectstart(collector) -> None:
    if isinstance(collector, pytest.Module):
        _CURRENT.append("file:" + collector.nodeid)
    if _rs is not None and isinstance(collector, pytest.Module):
        _COLLECTING.append((collector.nodeid, _Window()))


def pytest_collectreport(report) -> None:
    if _CURRENT and _CURRENT[-1] == "file:" + report.nodeid:
        _CURRENT.pop()
    if _COLLECTING and _COLLECTING[-1][0] == report.nodeid:
        nodeid, window = _COLLECTING.pop()
        seen = window.close(module_code_only=True)
        # A reach at module level only marks what the module computed from
        # it (the nodes that read that are caught when they run); a hit at
        # import, or a Python started at import, marks every pass under it.
        why = [w for w in _why({**seen, "reached": []}) if w]
        if seen["spawned"] > len(seen["children"]):
            why.append(f"started {seen['spawned']} Pythons while collected, {len(seen['children'])} reported")
        if why:
            _COLLECT_TAINT[nodeid or "."] = why


def pytest_runtest_logstart(nodeid: str, location) -> None:
    # Before the node's fixtures are set up: a stand-in used by a fixture is
    # used by the node.
    if _rs is not None:
        _NODE_WINDOW[nodeid] = _Window()
    _CURRENT.append(nodeid)


def pytest_runtest_logfinish(nodeid: str, location) -> None:
    if _CURRENT and _CURRENT[-1] == nodeid:
        _CURRENT.pop()


_NODE_WINDOW: dict[str, _Window] = {}


@pytest.hookimpl(hookwrapper=True)
def pytest_fixture_setup(fixturedef, request):
    """A fixture of a wider scope is set up in one node and used by many."""
    if _rs is None or fixturedef.scope == "function":
        yield
        return
    hits = _rs.unbuilt_hits()
    imports = _REACH.import_hits if _REACH is not None else 0
    reached = len(_REACH.reached) if _REACH is not None else 0
    spawns = _SPAWNS[0]
    outcome = yield
    why: list[str] = []
    own = (_rs.unbuilt_hits() - hits) - ((_REACH.import_hits if _REACH is not None else 0) - imports)
    if own > 0:
        why.append(f"used a stand-in {own} times")
    if _REACH is not None and len(_REACH.reached) > reached:
        why += [f"reached {line}" for line in _REACH.reached[reached:reached + 3]]
    if _SPAWNS[0] > spawns:
        why.append("started a Python")
    try:
        value = outcome.get_result()
    except BaseException:
        value = None
    if _REACH is not None and _REACH.tainted(value):
        why.append("its value holds a stand-in")
    if why:
        _FIXTURE_TAINT[id(fixturedef)] = (f"{fixturedef.argname} ({fixturedef.scope})", why)


def _node_reasons(item: pytest.Item, seen: dict) -> list[str]:
    why = _why(seen)
    for name, value in getattr(item, "funcargs", {}).items():
        if _REACH is not None and _REACH.tainted(value):
            why.append(f"{name} holds a stand-in")
    infos = getattr(getattr(item, "_fixtureinfo", None), "name2fixturedefs", {}) or {}
    for name in getattr(item, "fixturenames", ()):
        for fixturedef in infos.get(name, ()):
            if id(fixturedef) in _FIXTURE_TAINT:
                label, reasons = _FIXTURE_TAINT[id(fixturedef)]
                why.append(f"fixture {label}: {reasons[0]}")
    path = item.nodeid.split("::", 1)[0]
    _note_module_hits()
    for where, reasons in _COLLECT_TAINT.items():
        if path == where or (where.endswith("/") and (where == "./" or path.startswith(where))):
            why.append(f"while {where} was imported: {reasons[0]}")
    return why


_NOTED: dict[str, int] = {}


def _note_module_hits() -> None:
    """Hits a test module or a conftest made while it was imported mark every
    pass of that module, or of every module under the conftest's directory."""
    if _REACH is None:
        return
    root = Path(_SPEC["pinned_root"]).resolve()
    for filename, hits in _REACH.module_hits.items():
        if _NOTED.get(filename) == hits:
            continue
        _NOTED[filename] = hits
        try:
            rel = Path(filename).resolve().relative_to(root).as_posix()
        except ValueError:
            continue
        where = (str(Path(rel).parent) + "/").replace("./", "./", 1) if Path(rel).name == "conftest.py" else rel
        if where == "./" or where == "/":
            where = "./"
        _COLLECT_TAINT.setdefault(where, [])
        line = f"its module code used a stand-in {hits} times" if where == rel else f"{rel} used a stand-in {hits} times"
        _COLLECT_TAINT[where] = [line] + [r for r in _COLLECT_TAINT[where] if not r.startswith(("its module code", rel))]


def pytest_exception_interact(node, call, report) -> None:
    excinfo = getattr(call, "excinfo", None)
    unbuilt = excinfo is not None and _is_unbuilt(excinfo.value)
    if isinstance(report, pytest.CollectReport):
        _COLLECT_ERRORS[report.nodeid or "."] = {
            "unbuilt": unbuilt,
            "error": f"{excinfo.typename}: {str(excinfo.value)[:300]}" if excinfo else str(report.longrepr)[:300],
        }
    elif unbuilt:
        _OUTCOMES[report.nodeid] = "stub"


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item: pytest.Item, call):
    outcome = yield
    report = outcome.get_result()
    nodeid = item.nodeid
    if _OUTCOMES.get(nodeid) == "stub" or (call.excinfo is not None and _is_unbuilt(call.excinfo.value)):
        _OUTCOMES[nodeid] = "stub"
        if report.when == "teardown":
            _stub_by_outcome(nodeid)
        return
    if report.when == "call":
        if hasattr(report, "wasxfail"):
            _OUTCOMES[nodeid] = "xpassed" if report.passed else "xfailed"
        elif report.passed:
            _OUTCOMES[nodeid] = "passed"
        elif report.skipped:
            _OUTCOMES[nodeid] = "skipped"
        else:
            _OUTCOMES[nodeid] = "failed"
    elif report.when == "setup":
        if report.skipped:
            _OUTCOMES[nodeid] = "skipped"
        elif report.failed:
            _OUTCOMES[nodeid] = "error"
    elif report.when == "teardown" and report.failed and _OUTCOMES.get(nodeid) in (None, "passed"):
        _OUTCOMES[nodeid] = "error"
    if report.when == "teardown" and _rs is not None and nodeid in _NODE_WINDOW:
        seen = _NODE_WINDOW.pop(nodeid).close()
        why = _node_reasons(item, seen)
        if why:
            _REASONS[nodeid] = why[:8]
            if _OUTCOMES.get(nodeid) == "passed":
                _OUTCOMES[nodeid] = "stub"
                _PASSED_TOUCHING.add(nodeid)
            elif _OUTCOMES.get(nodeid) in ("failed", "error"):
                _TOUCHED.add(nodeid)
        elif seen["spawned"] > len(seen["children"]) and _OUTCOMES.get(nodeid) == "passed":
            _OUTCOMES[nodeid] = "spawned_python"
            _SPAWNED[nodeid] = [f"started {seen['spawned']} Pythons, {len(seen['children'])} reported back"]


def _stub_by_outcome(nodeid: str) -> None:
    """Close the window of a node that turned stub by its exception, so its
    reaches and child reports do not leak into the next node."""
    window = _NODE_WINDOW.pop(nodeid, None)
    if window is not None:
        window.close()



_COLLECTED: list[str] = []
# Nodes whose parameters hold a stand-in: pytest names such a parameter by the
# stand-in's __name__, not by the value the reference gives it, so the node id
# is not the reference's.
_PARAMETRIZED_BY_STAND_IN: list[str] = []


def _holds_stand_in(value: object, depth: int = 0) -> bool:
    if _rs is None or depth > 4:
        return False
    if isinstance(value, _rs._Unbuilt):
        return True
    if isinstance(value, (tuple, list)):
        return any(_holds_stand_in(v, depth + 1) for v in value)
    return False


def pytest_collection_modifyitems(session: pytest.Session, config: pytest.Config, items: list[pytest.Item]) -> None:
    _COLLECTED[:] = [item.nodeid for item in items]
    for item in items:
        callspec = getattr(item, "callspec", None)
        if callspec is not None:
            _PARAMS[item.nodeid] = {"function": item.nodeid.split("[", 1)[0],
                                    "indices": sorted((k, int(v)) for k, v in callspec.indices.items())}
    _PARAMETRIZED_BY_STAND_IN[:] = [
        item.nodeid for item in items
        if getattr(item, "callspec", None) is not None
        and any(_holds_stand_in(v) for v in item.callspec.params.values())
    ]


def _mark_source_shape() -> None:
    """Passes that read sources become ``source_shape``; done at the end, so a
    file whose helper read on behalf of a later test marks its earlier passes too."""
    for nodeid, outcome in _OUTCOMES.items():
        if outcome != "passed":
            continue
        reads = _SOURCE_READS.get(nodeid, []) + _COLLECT_READS.get(nodeid.split("::", 1)[0], [])
        if reads:
            _OUTCOMES[nodeid] = "source_shape"
            _SOURCE_SHAPE[nodeid] = reads


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    _check_loaded("session finish")
    _note_module_hits()
    left = _child_reports()
    if left:
        _PROBLEMS.append(f"{len(left)} child reports arrived outside any node")
    _mark_source_shape()
    target = _SPEC.get("summary")
    if not target:
        return
    out = {
        "mode": _SPEC.get("mode"),
        "exitstatus": int(exitstatus),
        "collected": _COLLECTED,
        "outcomes": _OUTCOMES,
        "touched_stub": sorted(_TOUCHED),
        "passed_touching_stub": sorted(_PASSED_TOUCHING),
        "source_reads": _SOURCE_SHAPE,
        "parametrized_by_stand_in": _PARAMETRIZED_BY_STAND_IN,
        "params": _PARAMS,
        "stub_reasons": _REASONS,
        "spawned_python": _SPAWNED,
        "collect_taint": _COLLECT_TAINT,
        "fixture_taint": sorted({label: why for label, why in _FIXTURE_TAINT.values()}.items()),
        "collection_errors": _COLLECT_ERRORS,
        "problems": _PROBLEMS,
        "unbuilt_hits": _rs.unbuilt_hits() if _rs is not None else 0,
    }
    Path(target).write_text(json.dumps(out, indent=1), encoding="utf-8")
