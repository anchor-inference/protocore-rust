# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""pytest plugin for run_upstream_tests.py: exact deselection and a summary.

The runner writes a JSON spec and names it in ``PROTOCORE_GATE_SPEC``:

* ``deselect`` — entries ``{"path", "name", "reason"}``. ``path`` is an absolute
  file path; ``name`` is a test's qualified name inside that file without its
  parametrisation (``test_x`` or ``TestCase::test_x``), or null for the whole
  file. An item is left out only when both match exactly, so a test of the same
  name in another file, or a name that merely contains the deselected one,
  still runs.
* ``summary`` — where to write the outcome counts, the failing, skipped,
  xfailed and xpassed node ids, every node id left to run after deselection,
  and the deselection entries that matched nothing.
"""
from __future__ import annotations

import json
import os
from pathlib import Path

import pytest

_SPEC_ENV = "PROTOCORE_GATE_SPEC"


def _spec() -> dict:
    path = os.environ.get(_SPEC_ENV)
    if not path:
        return {"deselect": [], "summary": None}
    return json.loads(Path(path).read_text(encoding="utf-8"))


_SPEC = _spec()
_MATCHED: set[int] = set()
_COLLECTED: list[str] = []


def _qualified_name(item: pytest.Item) -> str:
    _file, _, rest = item.nodeid.partition("::")
    return rest.split("[", 1)[0]


def pytest_collection_modifyitems(
    session: pytest.Session, config: pytest.Config, items: list[pytest.Item]
) -> None:
    by_path: dict[str, list[tuple[int, str | None]]] = {}
    for index, entry in enumerate(_SPEC["deselect"]):
        by_path.setdefault(entry["path"], []).append((index, entry["name"]))
    if not by_path:
        _COLLECTED[:] = [item.nodeid for item in items]
        return
    keep: list[pytest.Item] = []
    drop: list[pytest.Item] = []
    for item in items:
        entries = by_path.get(str(Path(item.path).resolve()))
        hit = None
        if entries:
            name = _qualified_name(item)
            for index, wanted in entries:
                if wanted is None or wanted == name:
                    hit = index
                    break
        if hit is None:
            keep.append(item)
        else:
            _MATCHED.add(hit)
            drop.append(item)
    if drop:
        config.hook.pytest_deselected(items=drop)
        items[:] = keep
    _COLLECTED[:] = [item.nodeid for item in keep]


def pytest_terminal_summary(terminalreporter, exitstatus: int, config: pytest.Config) -> None:
    target = _SPEC.get("summary")
    if not target:
        return
    stats = terminalreporter.stats
    collection_errors: list[str] = []
    test_errors: list[str] = []
    for report in stats.get("error", []):
        if isinstance(report, pytest.CollectReport):
            collection_errors.append(report.nodeid)
        else:
            test_errors.append(report.nodeid)
    counts = {
        key: len(stats.get(key, []))
        for key in ("passed", "failed", "skipped", "deselected", "xfailed", "xpassed")
    }
    counts["errors"] = len(test_errors)
    counts["collection_errors"] = len(collection_errors)
    unmatched = [
        entry for index, entry in enumerate(_SPEC["deselect"]) if index not in _MATCHED
    ]
    out = {
        "exitstatus": int(exitstatus),
        "counts": counts,
        "failed": [report.nodeid for report in stats.get("failed", [])],
        "skipped": [report.nodeid for report in stats.get("skipped", [])],
        "xfailed": [report.nodeid for report in stats.get("xfailed", [])],
        "xpassed": [report.nodeid for report in stats.get("xpassed", [])],
        "collected": list(_COLLECTED),
        "errors": test_errors,
        "collection_errors": collection_errors,
        "unmatched_deselections": unmatched,
    }
    Path(target).write_text(json.dumps(out, indent=2), encoding="utf-8")
