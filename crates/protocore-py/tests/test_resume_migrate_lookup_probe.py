# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Which ``migrate_snapshot`` ``resume_from_snapshot`` calls, and when: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by
pytest it asks nothing; ``test_resume_migrate_lookup.py`` runs it on the
reference interpreter and on the wheel and compares.

On the pin ``query_engine`` imports the name when the module loads and the
coroutine's body reads that global when it runs: a patch of
``protocore.runtime.query_engine.migrate_snapshot`` is what the resume calls,
one of ``protocore.contracts.snapshot`` is not, and nothing - neither the
migration nor its refusal - happens before the coroutine is first awaited.
"""
from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])
sys.path.insert(0, str(Path(__file__).parent))


def ask() -> dict:
    import protocore.contracts.snapshot as snapshot_module
    import protocore.runtime.query_engine as query_engine

    from test_resume_counter_range_probe import _base, _engine

    out: dict[str, Any] = {}
    real = query_engine.migrate_snapshot

    def patched(module: Any, calls: list[str], tag: str) -> Any:
        def spy(snapshot: Any, **kwargs: Any) -> Any:
            calls.append(tag)
            return real(snapshot, **kwargs)
        module.migrate_snapshot = spy
        return spy

    def restore() -> None:
        query_engine.migrate_snapshot = real
        snapshot_module.migrate_snapshot = real

    def where(name: str, module: Any) -> None:
        calls: list[str] = []
        patched(module, calls, name)
        try:
            asyncio.run(_engine().resume_from_snapshot(_base()))
        finally:
            restore()
        out[f"patched on {name}"] = calls

    where("query_engine", query_engine)
    where("contracts.snapshot", snapshot_module)

    calls: list[str] = []
    patched(query_engine, calls, "made")
    try:
        _engine().resume_from_snapshot(_base()).close()
    finally:
        restore()
    out["made and closed, never awaited"] = calls

    calls = []
    engine, snapshot = _engine(), _base()
    coroutine = engine.resume_from_snapshot(snapshot)
    patched(query_engine, calls, "after making")
    try:
        asyncio.run(coroutine)
    finally:
        restore()
    out["patched after the coroutine was made"] = calls

    for name, change in (("a future schema", {"schema_version": 10_000}),
                         ("a schema that is not a number", {"schema_version": "x"})):
        snapshot = {**_base(), **change}
        try:
            coroutine = _engine().resume_from_snapshot(snapshot)
        except Exception as error:  # noqa: BLE001 - the answer is the error
            out[name] = {"raised at": "call", "type": type(error).__name__}
            continue
        try:
            asyncio.run(coroutine)
        except Exception as error:  # noqa: BLE001
            out[name] = {"raised at": "await", "type": type(error).__name__}
        else:
            out[name] = {"raised at": None}

    def refusing(snapshot: Any, **kwargs: Any) -> Any:
        raise LookupError("refused by the host's patch")

    query_engine.migrate_snapshot = refusing
    try:
        try:
            coroutine = _engine().resume_from_snapshot(_base())
        except LookupError:
            out["a patch that raises"] = "call"
        else:
            try:
                asyncio.run(coroutine)
            except LookupError:
                out["a patch that raises"] = "await"
    finally:
        restore()
    return out


if __name__ == "__main__":
    print(json.dumps(ask(), sort_keys=True, default=str))
