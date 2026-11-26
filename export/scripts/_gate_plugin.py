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
* a Python it started used or reached a stand-in (its report says so);
* it, or a Python it started, tampered with the gate's ``sys.monitoring``
  tool (freed it, took its id, replaced a callback, changed its events): the
  tracing is armed again and the reason starts with ``tampered``.

A failure or error with one of those is listed in ``touched_stub``; a pass
turned ``stub`` in ``passed_touching_stub``.

``spawned_python`` is a pass that started a process that may be a Python
(seen by an audit hook: ``subprocess.Popen`` of a ``python*``, of
``sys.executable`` or of a shell - ``shell=True``, ``os.popen``,
``create_subprocess_shell`` - ``os.system``, ``os.posix_spawn``,
``os.spawn*``, ``os.exec*``, ``os.fork``) that no report accounts for: what
the child did with stand-ins is unknown, so the pass says nothing. Every
interpreter of the wheel venv writes a report at exit (``_gate_child.py``,
installed there by the runner), whatever environment the test gave it, and
refuses ``protocore`` from anywhere but the wheel. A report names the node
that started it (``PROTOCORE_GATE_NODE``, inherited, else the runner's
``current-node`` file when the child started) and its chain of parent pids:
it belongs to that node, even when it arrives after the node ended (the
nodes are settled again at the end of the session), and a ``Popen`` is
accounted for by a report whose chain holds the ``Popen``'s pid. Spawns
without a pid the runner can see (``os.system``, ``os.posix_spawn``,
``os.spawn*``) need a report each from distinct direct children of the
runner that no ``Popen`` claims. Counting is never across kinds, so one
child without a report is not made good by another that was not counted.

With ``swap`` in the spec (``none`` or ``absent``) and ``only`` (node ids)
the run is a rerun of those nodes with every stand-in replaced (see
``_gate_child.swap_stand_ins``); the summary then carries ``raw`` - pytest's
own outcome of each node - and ``swapped`` - how many names were replaced.
The runner turns a pass whose outcome changes into ``stub``.

A file or directory that fails to collect is recorded with whether its error
is an ``UnbuiltError``. ``params`` records, per parametrized node, its
function and the index of each parameter value, so the runner can match a
node pytest named after a stand-in with the reference's node.

With ``node_timeout`` in the spec (seconds, 0 = none) a node that runs
longer - its setup, call and teardown together - is interrupted, and again
every ``node_timeout_repeat`` seconds while it still runs: inside an event
loop every task of the loop is cancelled (a native turn ends on a cancel of
its consumer, while an exception raised into whatever the loop is stepping
reaches the turn as a failed host call), outside one a ``GateNodeTimeout``
(a ``BaseException``, so ``except Exception`` in the code under test does
not swallow it) is raised in the main thread. The node fails
and is listed in ``timed_out``; the session goes on. The exception is raised only
while the node's own setup, call or teardown runs (what pytest turns into the
node's failure): a signal that arrives between them, or while pytest builds a
report or the terminal writes a line, is noted for the node, whose teardown
report then fails it, and one that arrives after its teardown is dropped. A node still running
``node_timeout_grace`` seconds after its timeout (the main thread blocked
outside Python) ends the process with every thread's stack written to
``<summary>.stacks``: no summary then, and the runner says why.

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

import asyncio
import atexit
import faulthandler
import json
import os
import signal
import sys
import sysconfig
import threading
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
_child = None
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
    if _SPEC.get("swap"):
        swapped = _child.SWAPPED if _child is not None else {}
        if swapped.get("mode") != _SPEC["swap"]:
            _EARLY_PROBLEMS.append(f"the stand-ins were not swapped ({_SPEC['swap']!r} asked, "
                                   f"{swapped.get('mode')!r} done)")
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
_SPAWNS = [0]  # processes started so far that may be a Python
_SPAWN_LOG: dict[str, list[dict]] = {}  # window key -> what it started: kind, argv, Popen
_REPORTS: dict[str, list[dict]] = {}  # window key -> child reports that name it
_ORPHANS: list[dict] = []  # child reports that name no window
_NODE_ITEMS: dict[str, object] = {}  # node -> item, for nodes settled again at the end
_TAMPERED_OUTSIDE: list[str] = []
_RAW: dict[str, str] = {}  # node -> pytest's own outcome (reruns)
_DURATIONS: dict[str, float] = {}  # node -> seconds of its setup, call and teardown (the runner balances shards by it)
_STUB_NAMES: dict[str, list[str]] = {}  # node -> stand-ins its UnbuiltError named
_FAIL_TEXT: dict[str, str] = {}  # failed or error node -> what its first failure said (the chain's messages)
_ONLY: set[str] | None = set(_SPEC["only"]) if _SPEC.get("only") is not None else None
# node id or test file -> what the test read of the sources
_SOURCE_READS: dict[str, list[str]] = {}
_COLLECT_READS: dict[str, list[str]] = {}  # test file -> reads that mark all its passes
_SOURCE_SHAPE: dict[str, list[str]] = {}
_CURRENT: list[str] = []  # the node running, or the test file being collected


class _SourceReads:
    """Audit hook that notes which test read the pin's or the facade's sources."""

    def __init__(self, pinned_root: Path, site_packages: Path, note_spawns: bool = True) -> None:
        self.note_spawns = note_spawns
        self.pinned = str(pinned_root) + os.sep
        self.tests = str(pinned_root / "tests") + os.sep
        self.facade = str(site_packages / "protocore") + os.sep
        self.stdlib = tuple(
            str(Path(p).resolve()) + os.sep for p in {sysconfig.get_paths()["stdlib"], sysconfig.get_paths()["platstdlib"]}
        )
        self.active = True
        # Audit events keep arriving while the interpreter finalizes, after its
        # modules were cleared and every global of this one is ``None``. The hook
        # cannot be removed, so it is switched off before that: ``atexit`` runs
        # while the globals are still there.
        self.alive = True
        atexit.register(self.close)

    def close(self) -> None:
        """Stop reporting: the interpreter is about to tear its modules down."""
        self.alive = False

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
        if not self.alive:
            return
        if event in _SPAWN_EVENTS and self.note_spawns:
            _note_spawn(event, args, sys._getframe(1))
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


_SPAWN_EVENTS = frozenset({"subprocess.Popen", "os.posix_spawn", "os.exec", "os.fork", "os.forkpty", "os.spawn",
                           "os.system"})
# A shell may start any program, a Python too: a shell counts as one.
_SHELLS = frozenset({"sh", "bash", "dash", "zsh", "ksh", "mksh", "ash", "busybox", "fish", "csh", "tcsh"})


def _spawn_kind(event: str, args: tuple) -> tuple[str, list[str]]:
    """What an audit event starts: ``python``, ``shell``, ``fork`` or ``other``, and its argv."""
    if event in ("os.fork", "os.forkpty"):
        return "fork", []  # the child is this interpreter
    if event == "os.system":
        return "shell", ["/bin/sh", "-c", os.fsdecode(args[0])[:200] if args and args[0] else ""]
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
        return "python", []  # cannot tell: count it, a missing report then says so
    me = os.path.realpath(sys.executable)
    for name in names:
        base = os.path.basename(name)
        if base.startswith("python") and base[6:].replace(".", "").isdigit() or base == "python":
            return "python", argv[:4]
        if os.sep in name and os.path.realpath(name) == me:
            return "python", argv[:4]
    for name in names:
        if os.path.basename(name) in _SHELLS:
            return "shell", argv[:4]
    return "other", argv[:4]


def _spawns_python(event: str, args: tuple) -> bool:
    """Whether the process an audit event starts may be a Python interpreter."""
    return _spawn_kind(event, args)[0] != "other"


def _note_spawn(event: str, args: tuple, frame) -> None:
    """Record a process the window started; ``frame`` is the code that raised the event."""
    if event == "os.posix_spawn" and frame is not None and frame.f_code.co_filename.endswith("subprocess.py"):
        return  # subprocess.Popen spawning: its own event has been counted
    kind, argv = _spawn_kind(event, args)
    popen = None
    if event == "subprocess.Popen" and frame is not None:
        candidate = frame.f_locals.get("self")
        if type(candidate).__name__ == "Popen":
            popen = candidate
    # A Popen is accounted for by its pid; without one a spawn of anything
    # may be the Python a report comes from, so it counts as one.
    maybe_python = kind != "other" or popen is None
    if maybe_python:
        _SPAWNS[0] += 1
    key = _CURRENT[-1] if _CURRENT else ""
    _SPAWN_LOG.setdefault(key, []).append({"event": event, "kind": kind, "argv": argv, "popen": popen,
                                          "maybe_python": maybe_python})


def _unbuilt_errors(exc: BaseException | None) -> list[BaseException]:
    """Every ``protocore._rs.UnbuiltError`` in the chain of causes of ``exc``."""
    found: list[BaseException] = []
    seen: set[int] = set()
    stack = [exc]
    while stack:
        current = stack.pop()
        if current is None or id(current) in seen:
            continue
        seen.add(id(current))
        if type(current).__name__ == "UnbuiltError" and type(current).__module__ == "protocore._rs":
            found.append(current)
        stack.append(current.__cause__)
        stack.append(current.__context__)
        if isinstance(current, BaseExceptionGroup):
            stack.extend(current.exceptions)
    return found


def _is_unbuilt(exc: BaseException | None) -> bool:
    return bool(_unbuilt_errors(exc))


def _unbuilt_names(exc: BaseException | None) -> list[str]:
    """The qualified names of the stand-ins whose ``UnbuiltError`` is in the chain
    (the message starts with the name: ``protocore.m.X is not built yet``)."""
    names = []
    for error in _unbuilt_errors(exc):
        text = str(error)
        name = text.split(" is not built yet", 1)[0] if " is not built yet" in text else ""
        if name and name not in names:
            names.append(name)
    return names


#: The most of a failure's text kept per node.
_FAIL_TEXT_LIMIT = 8000


def _failure_text(report: pytest.TestReport) -> str:
    """What a failed report says, for the gate to compare with an exception's ``expect``.

    The message of every exception of the chain (the cause and the context
    included) and the ``E`` lines of its traceback, which carry pytest's
    assert rewriting; not the captured output and logs, which are no part of
    the failure.
    """
    longrepr = report.longrepr
    chain = getattr(longrepr, "chain", None)
    parts: list[str] = []
    if chain:
        for traceback, crash, _ in chain:
            if crash is not None:
                parts.append(crash.message)
            for entry in getattr(traceback, "reprentries", []):
                parts.extend(line[1:].strip() for line in getattr(entry, "lines", []) if line.startswith("E "))
    elif longrepr is not None:
        parts.append(str(longrepr))
    return "\n".join(dict.fromkeys(p for p in parts if p))[:_FAIL_TEXT_LIMIT]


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

    def __init__(self, key: str) -> None:
        self.key = key
        _KEYS.add(key)
        self.hits = _rs.unbuilt_hits()
        self.imports = _REACH.import_hits if _REACH is not None else 0
        self.spawns = _SPAWNS[0]
        _set_current(key)
        if _REACH is not None:
            outside = _REACH.window()
            if outside:
                _TAMPERED_OUTSIDE.extend(f"before {key}: {line}" for line in outside)

    def close(self, module_code_only: bool = False) -> dict:
        """``module_code_only``: leave the hits out (a collection window: pytest
        itself reads attributes of every name a test module binds, so what the
        module's own code did is counted per file by ``Reach.module_hits``)."""
        if module_code_only:
            own = 0
        else:
            own = (_rs.unbuilt_hits() - self.hits) - ((_REACH.import_hits if _REACH is not None else 0) - self.imports)
        reached = _REACH.settle() if _REACH is not None else []
        tampered = list(_REACH.tampered) if _REACH is not None else []
        _set_current(None)
        _gather_reports()
        return {"own_hits": own, "reached": reached, "tampered": tampered,
                "children": _REPORTS.get(self.key, []), "unaccounted": _unaccounted(self.key),
                "spawned": _SPAWNS[0] - self.spawns}


_KEYS: set[str] = set()  # every window opened: a node id, or "file:" and a test file


def _set_current(key: str | None) -> None:
    """Tell the Pythons started from now on which window started them."""
    if key is None:
        os.environ.pop(_child.NODE_ENV if _child is not None else "PROTOCORE_GATE_NODE", None)
    elif _child is not None:
        os.environ[_child.NODE_ENV] = key
    if _CHILD_DIR is None or _child is None:
        return
    target = _CHILD_DIR / _child.CURRENT_NODE
    tmp = target.with_suffix(".tmp")
    tmp.write_text(json.dumps({"node": key, "runner": os.getpid()}), encoding="utf-8")
    tmp.replace(target)


def _gather_reports() -> None:
    """Read the reports children wrote and file each under the window it names."""
    if _CHILD_DIR is None or not _CHILD_DIR.is_dir():
        return
    for path in sorted(_CHILD_DIR.glob("*.json")):
        try:
            report = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        path.unlink(missing_ok=True)
        key = report.get("node")
        if isinstance(key, str) and key in _KEYS:
            _REPORTS.setdefault(key, []).append(report)
        else:
            _ORPHANS.append(report)


def _unaccounted(key: str) -> list[str]:
    """The processes a window started that may be a Python and that no report accounts for.

    A ``Popen`` is accounted for by a report whose pid or chain of parents
    holds its pid (a shell's Python has the shell for a parent); one of a
    program that is neither a Python nor a shell needs none. A spawn without
    a pid the runner can see (``os.system``, ``os.posix_spawn``,
    ``os.spawn*``, ``os.fork``) needs a report from a direct child of the
    runner of its own: one that no ``Popen`` claims and no other such spawn
    has counted.
    """
    spawns = _SPAWN_LOG.get(key, [])
    if not spawns:
        return []
    reports = _REPORTS.get(key, [])
    me = os.getpid()
    claimed: set[int] = set()
    missing: list[str] = []
    for spawn in spawns:
        popen = spawn["popen"]
        if popen is None:
            continue
        pid = getattr(popen, "pid", None)
        if pid is None:
            continue  # it never started
        mine = [i for i, r in enumerate(reports) if r.get("pid") == pid or pid in (r.get("ancestors") or [])]
        claimed.update(mine)
        if spawn["kind"] != "other" and not mine:
            missing.append(f"{spawn['kind']} {spawn['argv'][:3]} (pid {pid}) sent no report")
    pidless = [s for s in spawns if s["popen"] is None and s["maybe_python"]]
    if pidless:
        tops: set[int] = set()
        for i, report in enumerate(reports):
            if i in claimed:
                continue
            chain = [report.get("pid")] + list(report.get("ancestors") or [])
            if me in chain and chain.index(me) > 0:
                tops.add(chain[chain.index(me) - 1])
        if len(tops) < len(pidless):
            events = ", ".join(sorted({f"{s['event']} ({s['kind']})" for s in pidless}))
            missing.append(f"{len(pidless)} started without a pid the runner sees ({events}), "
                           f"{len(tops)} distinct children reported")
    return missing


def _child_why(children: list[dict]) -> list[str]:
    why: list[str] = []
    for child in children:
        label = f"python {child.get('argv', [])[:2]}"
        own = child.get("hits", 0) - child.get("import_hits", 0)
        if own > 0:
            why.append(f"{label} used a stand-in {own} times")
        why += [f"{label} reached {line}" for line in child.get("reached", [])[:3]]
        why += [f"{label} tampered with the gate's tracing: {line}" for line in child.get("tampered", [])[:2]]
    return why


def _why(seen: dict) -> list[str]:
    """Why a window did not run on built code; empty when it did."""
    why: list[str] = []
    if seen["own_hits"] > 0:
        why.append(f"used a stand-in {seen['own_hits']} times")
    why += [f"tampered with the gate's tracing: {line}" for line in seen.get("tampered", [])[:3]]
    why += [f"reached {line}" for line in seen["reached"][:5]]
    why += _child_why(seen["children"])
    return why


_COLLECTING: list[tuple[str, _Window | None]] = []


def pytest_collectstart(collector) -> None:
    if isinstance(collector, pytest.Module):
        _CURRENT.append("file:" + collector.nodeid)
    if _rs is not None and isinstance(collector, pytest.Module):
        _COLLECTING.append((collector.nodeid, _Window("file:" + collector.nodeid)))


def _collect_why(seen: dict) -> list[str]:
    # A reach at module level only marks what the module computed from it
    # (the nodes that read that are caught when they run); a hit at import,
    # a Python started at import, or tampering marks every pass under it.
    why = [w for w in _why({**seen, "reached": []}) if w]
    why += [f"started while collected: {line}" for line in seen["unaccounted"][:3]]
    return why


def pytest_collectreport(report) -> None:
    if _CURRENT and _CURRENT[-1] == "file:" + report.nodeid:
        _CURRENT.pop()
    if _COLLECTING and _COLLECTING[-1][0] == report.nodeid:
        nodeid, window = _COLLECTING.pop()
        why = _collect_why(window.close(module_code_only=True))
        if why:
            _COLLECT_TAINT[nodeid or "."] = why


# --- the native path -------------------------------------------------------
# On the reference, which nodes ran the turn: sys.monitoring (its own tool
# id, PY_START, disabled at once for every other code object) notes the
# functions below per node. On the wheel, how the extension's process
# counters (``protocore._rs.runtime_info()``, when the extension has it)
# moved per node. The runner compares the two.
_TURN_TOOL = 5
_TURN_FUNCTIONS = {
    "protocore/runtime/query_engine.py": {"QueryEngine.run", "QueryEngine.answer_pending",
                                          "QueryEngine.resume_from_snapshot"},
    "protocore/runtime/query.py": {"_query", "_query_raw", "_drive_turn", "resume", "resume_interrupts",
                                   "answer_pending", "resume_approved_tool"},
}
_TURNS: dict[str, list[str]] = {}  # node -> turn functions it ran (reference)
_TRACE: dict[str, dict[str, int]] = {}  # node -> how the runtime counters moved (wheel)
_INFO_AT: dict[str, dict[str, int]] = {}
_RUNTIME_INFO = getattr(_rs, "runtime_info", None) if _rs is not None else None


def _arm_turn_trace() -> None:
    monitoring = sys.monitoring
    try:
        monitoring.use_tool_id(_TURN_TOOL, "protocore-gate-turns")
    except ValueError:
        _PROBLEMS.append(f"sys.monitoring tool {_TURN_TOOL} is taken: the reference's turn nodes are not traced")
        return
    wanted = {suffix: names for suffix, names in _TURN_FUNCTIONS.items()}

    def on_start(code, offset):
        filename = code.co_filename.replace(os.sep, "/")
        names = next((n for suffix, n in wanted.items() if filename.endswith(suffix)), None)
        if names is None or code.co_qualname not in names:
            return monitoring.DISABLE
        node = next((k for k in reversed(_CURRENT) if not k.startswith("file:")), None)
        if node is not None:
            seen = _TURNS.setdefault(node, [])
            if code.co_qualname not in seen:
                seen.append(code.co_qualname)
        return None

    monitoring.register_callback(_TURN_TOOL, monitoring.events.PY_START, on_start)
    monitoring.set_events(_TURN_TOOL, monitoring.events.PY_START)
    # The callback reads module globals, which the interpreter clears before
    # its last code runs: stop it while they are still there.
    atexit.register(monitoring.set_events, _TURN_TOOL, 0)


if not _WHEEL and _SPEC.get("summary"):
    _arm_turn_trace()
    # Which nodes read the package's sources on the reference: the same
    # audit hook as on the wheel, over the pinned checkout the reference runs
    # from. The reference's outcomes stay what pytest says; the reads go to
    # ``reference_source_reads`` (export/scripts/check_source_shape.py).
    sys.addaudithook(_SourceReads(Path.cwd().resolve(), Path.cwd().resolve() / ".no-facade", note_spawns=False))


def _runtime_info() -> dict[str, int]:
    try:
        return {k: int(v) for k, v in dict(_RUNTIME_INFO()).items()}  # type: ignore[misc]
    except Exception as exc:  # noqa: BLE001 - a broken counter is a problem of the run
        _PROBLEMS.append(f"protocore._rs.runtime_info() failed: {type(exc).__name__}: {exc}")
        return {}


def _reference_reads() -> dict[str, list[str]]:
    """Per node of the reference, what it read of the pinned sources, or what
    its file (collection, a helper of the tests) read on its behalf."""
    out = {}
    for nodeid in _COLLECTED:
        reads = _SOURCE_READS.get(nodeid, []) + _COLLECT_READS.get(nodeid.split("::", 1)[0], [])
        if reads:
            out[nodeid] = reads
    return out


def _check_engine() -> dict:
    """The wheel's ``QueryEngine`` is the native core's subclass, once it is built.

    Read only when a test has imported the module: the plugin imports
    nothing of the facade beyond ``protocore`` itself.
    """
    module = sys.modules.get("protocore.runtime.query_engine")
    if module is None or _rs is None:
        return {"seen": False}
    if _SPEC.get("swap"):
        # The identity rerun replaced every stand-in with None or deleted it:
        # what the module holds then says nothing about the wheel's engine.
        return {"seen": True, "swapped": _SPEC["swap"]}
    engine = getattr(module, "QueryEngine", None)
    if isinstance(engine, _rs._Unbuilt):
        return {"seen": True, "built": False}
    core = getattr(_rs, "QueryEngineCore", None)
    in_mro = core is not None and core in getattr(engine, "__mro__", ())
    if not in_mro:
        _PROBLEMS.append("protocore.runtime.query_engine.QueryEngine is built but protocore._rs.QueryEngineCore "
                         f"is not in its MRO ({getattr(engine, '__mro__', engine)!r})")
    return {"seen": True, "built": True, "core_in_mro": in_mro}


class GateNodeTimeout(BaseException):
    """A node ran past the gate's time per node."""


_NODE_TIMEOUT = float(_SPEC.get("node_timeout") or 0)
_NODE_TIMEOUT_REPEAT = float(_SPEC.get("node_timeout_repeat") or 0)
_NODE_TIMEOUT_GRACE = float(_SPEC.get("node_timeout_grace") or 0)
_TIMED_OUT: dict[str, float] = {}  # node -> the timeout it ran past
_STACKS: list = []  # the open file the hard stop writes the stacks to
_ALARM_BEFORE: list = []  # the SIGALRM handler a node's timeout replaced
#: The node whose setup, call or teardown is running now (``None`` between them). Only inside one is a node's code on the stack
#: under ``CallInfo.from_call``, which turns an exception into the node's failure; anywhere else (pytest building a report, the
#: terminal writing a line, a hook of the session) the same exception ends the session.
_PHASE: list = [None]
_ENDED: set[str] = set()  # nodes whose teardown is over: a timeout after it has nothing to fail


def _arm_node_timeout(nodeid: str) -> None:
    if _NODE_TIMEOUT <= 0 or threading.current_thread() is not threading.main_thread():
        return

    def on_alarm(signum, frame):
        if _PHASE[0] != nodeid:
            # The signal came while pytest was between the node's phases or writing about them (a report, a line of the
            # terminal): an exception raised here is not the node's failure but an ``INTERNALERROR`` that ends the session.
            # A node that has ended has nothing to fail; one that has not is failed by the report of its teardown
            # (``_TIMED_OUT``), and the next alarm, in a phase, interrupts whatever it still runs.
            if nodeid not in _ENDED:
                _TIMED_OUT.setdefault(nodeid, _NODE_TIMEOUT)
            return
        _TIMED_OUT[nodeid] = _NODE_TIMEOUT
        message = f"{nodeid} ran past the gate's {_NODE_TIMEOUT:g} s per node"
        try:
            running = asyncio.get_running_loop()
        except RuntimeError:
            running = None
        if running is None:
            raise GateNodeTimeout(message)
        # Inside an event loop the exception would land in whatever the loop
        # is stepping - a host coroutine a native turn awaits takes it as
        # that call's failure and the turn goes on. A cancel of the loop's
        # tasks is what a turn answers by ending.
        for task in asyncio.all_tasks(running):
            task.cancel(message)

    _ALARM_BEFORE[:] = [signal.signal(signal.SIGALRM, on_alarm)]
    signal.setitimer(signal.ITIMER_REAL, _NODE_TIMEOUT, _NODE_TIMEOUT_REPEAT)
    if _NODE_TIMEOUT_GRACE > 0:
        if not _STACKS:
            target = _SPEC.get("summary")
            path = Path(target + ".stacks") if target else None
            _STACKS.append(path.open("w", encoding="utf-8") if path else sys.__stderr__)
        faulthandler.dump_traceback_later(_NODE_TIMEOUT + _NODE_TIMEOUT_GRACE, exit=True, file=_STACKS[0])


def _disarm_node_timeout() -> None:
    if _NODE_TIMEOUT <= 0 or threading.current_thread() is not threading.main_thread():
        return
    signal.setitimer(signal.ITIMER_REAL, 0)
    if _ALARM_BEFORE:
        signal.signal(signal.SIGALRM, _ALARM_BEFORE.pop())
    if _NODE_TIMEOUT_GRACE > 0:
        faulthandler.cancel_dump_traceback_later()


def _phase_of(item: pytest.Item):
    _PHASE[0] = item.nodeid
    try:
        yield
    finally:
        _PHASE[0] = None


@pytest.hookimpl(hookwrapper=True, tryfirst=True)
def pytest_runtest_setup(item: pytest.Item):
    yield from _phase_of(item)


@pytest.hookimpl(hookwrapper=True, tryfirst=True)
def pytest_runtest_call(item: pytest.Item):
    yield from _phase_of(item)


@pytest.hookimpl(hookwrapper=True, tryfirst=True)
def pytest_runtest_teardown(item: pytest.Item, nextitem):
    yield from _phase_of(item)


def pytest_runtest_logstart(nodeid: str, location) -> None:
    _ENDED.discard(nodeid)
    _arm_node_timeout(nodeid)
    # Before the node's fixtures are set up: a stand-in used by a fixture is
    # used by the node.
    if _rs is not None:
        _NODE_WINDOW[nodeid] = _Window(nodeid)
    if _RUNTIME_INFO is not None:
        _INFO_AT[nodeid] = _runtime_info()
    _CURRENT.append(nodeid)


def pytest_runtest_logfinish(nodeid: str, location) -> None:
    _disarm_node_timeout()
    if _CURRENT and _CURRENT[-1] == nodeid:
        _CURRENT.pop()
    if _RUNTIME_INFO is not None and nodeid in _INFO_AT:
        before, now = _INFO_AT.pop(nodeid), _runtime_info()
        moved = {k: v - before.get(k, 0) for k, v in now.items() if v != before.get(k, 0)}
        if moved:
            _TRACE[nodeid] = moved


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
            "names": _unbuilt_names(excinfo.value) if excinfo is not None else [],
        }
    elif unbuilt:
        _OUTCOMES[report.nodeid] = "stub"
        _note_stub_names(report.nodeid, excinfo.value)


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item: pytest.Item, call):
    if call.when == "teardown":
        _ENDED.add(item.nodeid)
    outcome = yield
    report = outcome.get_result()
    nodeid = item.nodeid
    if report.when == "call":
        _RAW[nodeid] = ("xpassed" if report.passed else "xfailed") if hasattr(report, "wasxfail") else report.outcome
    elif report.when == "setup" and not report.passed:
        _RAW[nodeid] = "skipped" if report.skipped else "error"
    elif report.when == "teardown" and report.failed:
        _RAW[nodeid] = "error"
    if _OUTCOMES.get(nodeid) == "stub" or (call.excinfo is not None and _is_unbuilt(call.excinfo.value)):
        _OUTCOMES[nodeid] = "stub"
        if call.excinfo is not None:
            _note_stub_names(nodeid, call.excinfo.value)
        if report.when == "teardown":
            _stub_by_outcome(nodeid)
        return
    if report.failed and nodeid not in _FAIL_TEXT:
        _FAIL_TEXT[nodeid] = _failure_text(report)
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
    if report.when == "teardown" and nodeid in _TIMED_OUT and _OUTCOMES.get(nodeid) in (None, "passed"):
        # The timeout was swallowed and the node ended on its own after it.
        _OUTCOMES[nodeid] = "failed"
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
        elif seen["unaccounted"] and _OUTCOMES.get(nodeid) == "passed":
            _OUTCOMES[nodeid] = "spawned_python"
            _SPAWNED[nodeid] = seen["unaccounted"][:5]


def _note_stub_names(nodeid: str, exc: BaseException | None) -> None:
    names = _STUB_NAMES.setdefault(nodeid, [])
    names.extend(n for n in _unbuilt_names(exc) if n not in names)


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


def pytest_runtest_logreport(report: pytest.TestReport) -> None:
    _DURATIONS[report.nodeid] = _DURATIONS.get(report.nodeid, 0.0) + report.duration


def pytest_collection_modifyitems(session: pytest.Session, config: pytest.Config, items: list[pytest.Item]) -> None:
    if _ONLY is not None:
        # A rerun: the nodes the runner names, nothing else of the files.
        dropped = [item for item in items if item.nodeid not in _ONLY]
        items[:] = [item for item in items if item.nodeid in _ONLY]
        if dropped:
            config.hook.pytest_deselected(items=dropped)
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


def _settle_children() -> None:
    """Settle again every window that started a process or got a report.

    A child may report after its node ended (a ``Popen`` nobody waited for):
    its report still names the node, and what it says counts there. A pass
    whose children used or reached a stand-in becomes ``stub``; one with a
    spawn no report accounts for, ``spawned_python``; a ``spawned_python``
    whose missing report came late and says nothing becomes a pass again.
    """
    _gather_reports()
    for key in sorted(set(_SPAWN_LOG) | set(_REPORTS)):
        if not key:
            continue
        children = _REPORTS.get(key, [])
        why = _child_why(children)
        missing = _unaccounted(key)
        if key.startswith("file:"):
            where = key[len("file:"):] or "."
            extra = why + [f"started while collected: {line}" for line in missing[:3]]
            if not extra:
                continue
            _COLLECT_TAINT[where] = list(dict.fromkeys(_COLLECT_TAINT.get(where, []) + extra))
            for nodeid, outcome in list(_OUTCOMES.items()):
                if nodeid.split("::", 1)[0] == where and outcome in ("passed", "spawned_python"):
                    _OUTCOMES[nodeid] = "stub"
                    _PASSED_TOUCHING.add(nodeid)
                    _SPAWNED.pop(nodeid, None)
                    _REASONS[nodeid] = (_REASONS.get(nodeid, []) + [f"while {where} was imported: {extra[0]}"])[:8]
            continue
        outcome = _OUTCOMES.get(key)
        if why:
            if outcome in ("passed", "spawned_python"):
                _OUTCOMES[key] = "stub"
                _PASSED_TOUCHING.add(key)
                _SPAWNED.pop(key, None)
            elif outcome in ("failed", "error"):
                _TOUCHED.add(key)
            _REASONS[key] = list(dict.fromkeys(_REASONS.get(key, []) + why))[:8]
        elif missing:
            if outcome == "passed":
                _OUTCOMES[key] = "spawned_python"
                _SPAWNED[key] = missing[:5]
        elif outcome == "spawned_python" and not _REASONS.get(key):
            _OUTCOMES[key] = "passed"
            _SPAWNED.pop(key, None)


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    _check_loaded("session finish")
    _note_module_hits()
    if _rs is not None:
        _settle_children()
        if _REACH is not None:
            outside = _REACH.check()
            if outside:
                _TAMPERED_OUTSIDE.extend(f"after the last node: {line}" for line in outside)
    if _ORPHANS:
        _PROBLEMS.append(f"{len(_ORPHANS)} child reports name no node of this session: "
                         + "; ".join(f"{r.get('argv', [])[:2]} node={r.get('node')!r}" for r in _ORPHANS[:3]))
    if _TAMPERED_OUTSIDE:
        _PROBLEMS.append("the gate's tracing was changed outside any node (armed again): "
                         + "; ".join(_TAMPERED_OUTSIDE[:3]))
    if _WHEEL:
        _mark_source_shape()
    engine = _check_engine() if _WHEEL else {}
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
        "stub_names": _STUB_NAMES,
        "failure_text": {n: t for n, t in _FAIL_TEXT.items() if _OUTCOMES.get(n) in ("failed", "error")},
        "turns": _TURNS,
        "reference_source_reads": {} if _WHEEL else _reference_reads(),
        "trace": _TRACE,
        "runtime_info": _RUNTIME_INFO is not None,
        "engine": engine,
        "spawned_python": _SPAWNED,
        "collect_taint": _COLLECT_TAINT,
        "fixture_taint": sorted({label: why for label, why in _FIXTURE_TAINT.values()}.items()),
        "collection_errors": _COLLECT_ERRORS,
        "problems": _PROBLEMS,
        "unbuilt_hits": _rs.unbuilt_hits() if _rs is not None else 0,
        "raw": _RAW,
        "timed_out": _TIMED_OUT,
        "durations": {n: round(d, 4) for n, d in _DURATIONS.items()},
        "swapped": dict(_child.SWAPPED) if _child is not None and _SPEC.get("swap") else None,
    }
    Path(target).write_text(json.dumps(out, indent=1), encoding="utf-8")
