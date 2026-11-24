# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A snapshot whose ``history`` or ``run_cause`` the models refuse for depth: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_resume_deep_validation.py`` runs it on the reference
interpreter and on the wheel and compares.

``resume_from_snapshot`` validates each history item with ``Message`` and the
run cause with ``RunCause``, whose validators refuse metadata and arguments
nested past 200 levels with a ``ValidationError``. The wheel's own limit for
the depth it converts is 256 (``PROTOCORE_SNAPSHOT_MAX_DEPTH``): a value the
models refuse is their ``ValidationError`` on both sides of it.
"""
from __future__ import annotations

import asyncio
import copy
import json
import sys

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def nest(depth: int) -> object:
    value: object = 1
    for _ in range(depth):
        value = {"a": value}
    return value


def main() -> dict:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    def engine() -> QueryEngine:
        return QueryEngine(
            config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                     rc=LoopConstants(model_context_window=65536)),
            llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
            event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
            skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())

    base = engine().snapshot()

    def message(**fields: object) -> dict:
        return {"role": "user", "content_blocks": [{"kind": "text", "text": "x"}], "metadata": {}, **fields}

    def tool_use(arguments: object) -> dict:
        return message(role="assistant",
                       content_blocks=[{"kind": "tool_use", "id": "i", "name": "n", "arguments": arguments}])

    def resume(**fields: object) -> dict:
        snapshot = copy.deepcopy(base)
        snapshot.update(fields)
        target = engine()
        before = target.snapshot()
        try:
            asyncio.run(target.resume_from_snapshot(snapshot))
        except Exception as error:  # noqa: BLE001 - the answer is the error
            lines = str(error).splitlines()
            return {"raised": [c.__name__ for c in type(error).__mro__ if c.__name__ in ("ValidationError", "ValueError")],
                    "title": getattr(error, "title", None), "first line": lines[0][:140] if lines else "",
                    "text": [line[:100] for line in lines[1:5]], "changed": target.snapshot() != before}
        return {"ok": True, "changed": target.snapshot() != before}

    out: dict = {}
    for depth in (150, 210, 255, 257, 300, 1500):
        out[f"history metadata depth {depth}"] = resume(history=[message(metadata=nest(depth))])
    out["history tool arguments depth 300"] = resume(history=[tool_use(nest(300))])
    out["history, the deep one second"] = resume(history=[message(), message(metadata=nest(300))])
    out["history, a bad role before the deep one"] = resume(history=[message(role="zzz"), message(metadata=nest(300))])
    for depth in (150, 210, 300, 1500):
        out[f"run_cause depth {depth}"] = resume(run_cause={"kind": "x", "detail": nest(depth)})
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
