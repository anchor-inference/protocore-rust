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
``skipped``, ``xfailed``, ``xpassed``, or ``stub``: an exception whose chain
of causes holds ``protocore._rs.UnbuiltError``, raised in setup, call or
teardown, or a pass during which a stand-in was used. The extension counts
every use of a stand-in (``unbuilt_hits``), including the ones that do not
raise - a hash lookup, a dunder read - and the ones whose ``UnbuiltError`` a
``pytest.raises(Exception)`` or an ``except Exception`` swallowed. A node
whose count moved between the start of its setup and the end of its teardown
did not pass on built code: a pass becomes ``stub`` and is listed in
``passed_touching_stub``, a failure or error is listed in ``touched_stub``.
A file or directory that fails to collect is recorded with whether its error
is an ``UnbuiltError``.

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
if _WHEEL:
    import protocore  # noqa: F401  (from the wheel, before the upstream root is on sys.path)
    import protocore._rs as _rs
else:
    _rs = None

_OUTCOMES: dict[str, str] = {}
_TOUCHED: set[str] = set()
_PASSED_TOUCHING: set[str] = set()
_COLLECT_ERRORS: dict[str, dict] = {}
_HITS_BEFORE: dict[str, int] = {}
_PROBLEMS: list[str] = []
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


def pytest_collectstart(collector) -> None:
    if isinstance(collector, pytest.Module):
        _CURRENT.append("file:" + collector.nodeid)


def pytest_collectreport(report) -> None:
    if _CURRENT and _CURRENT[-1] == "file:" + report.nodeid:
        _CURRENT.pop()


def pytest_runtest_logstart(nodeid: str, location) -> None:
    # Before the node's fixtures are set up: a stand-in used by a fixture is
    # used by the node.
    if _rs is not None:
        _HITS_BEFORE[nodeid] = _rs.unbuilt_hits()
    _CURRENT.append(nodeid)


def pytest_runtest_logfinish(nodeid: str, location) -> None:
    if _CURRENT and _CURRENT[-1] == nodeid:
        _CURRENT.pop()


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
    if _OUTCOMES.get(nodeid) == "stub":
        return
    if call.excinfo is not None and _is_unbuilt(call.excinfo.value):
        _OUTCOMES[nodeid] = "stub"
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
    if report.when == "teardown" and _rs is not None and _rs.unbuilt_hits() != _HITS_BEFORE.get(nodeid, 0):
        if _OUTCOMES.get(nodeid) == "passed":
            _OUTCOMES[nodeid] = "stub"
            _PASSED_TOUCHING.add(nodeid)
        elif _OUTCOMES.get(nodeid) in ("failed", "error"):
            _TOUCHED.add(nodeid)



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
        "collection_errors": _COLLECT_ERRORS,
        "problems": _PROBLEMS,
        "unbuilt_hits": _rs.unbuilt_hits() if _rs is not None else 0,
    }
    Path(target).write_text(json.dumps(out, indent=1), encoding="utf-8")
