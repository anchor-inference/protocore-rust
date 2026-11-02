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
"""
from __future__ import annotations

import json
import os
import sys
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


def pytest_runtest_logstart(nodeid: str, location) -> None:
    # Before the node's fixtures are set up: a stand-in used by a fixture is
    # used by the node.
    if _rs is not None:
        _HITS_BEFORE[nodeid] = _rs.unbuilt_hits()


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


def pytest_collection_modifyitems(session: pytest.Session, config: pytest.Config, items: list[pytest.Item]) -> None:
    _COLLECTED[:] = [item.nodeid for item in items]


def pytest_sessionfinish(session: pytest.Session, exitstatus: int) -> None:
    _check_loaded("session finish")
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
        "collection_errors": _COLLECT_ERRORS,
        "problems": _PROBLEMS,
        "unbuilt_hits": _rs.unbuilt_hits() if _rs is not None else 0,
    }
    Path(target).write_text(json.dumps(out, indent=1), encoding="utf-8")
