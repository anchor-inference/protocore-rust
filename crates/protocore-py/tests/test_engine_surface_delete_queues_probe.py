# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``del engine._steer_queue`` and ``del engine._follow_up_queue``: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_engine_surface_delete_queues.py`` runs it on the
reference interpreter and on the wheel and compares.

The pin's engine keeps the two live-control queues as attributes: deleting one
removes it (reading it, a snapshot and ``hasattr`` then fail or say no) until
the host assigns it again.
"""
from __future__ import annotations

import json
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def call(read: Callable[[], Any]) -> dict:
    try:
        value = read()
        return {"value": value if isinstance(value, (bool, int, str, type(None))) else repr(value)[:120]}
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__, "message": str(error)[:160]}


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

    out: dict = {}
    for name, other in (("_steer_queue", "_follow_up_queue"), ("_follow_up_queue", "_steer_queue")):
        e = engine()
        held = getattr(e, name)
        out[f"{name} del"] = call(lambda: delattr(e, name))
        out[f"{name} hasattr"] = call(lambda: hasattr(e, name))
        out[f"{name} getattr"] = call(lambda: getattr(e, name))
        out[f"{name} getattr default"] = call(lambda: getattr(e, name, "gone"))
        out[f"{name} in dir"] = call(lambda: name in dir(e))
        out[f"{name} in vars"] = call(lambda: name in vars(e))
        out[f"{name} the other is still there"] = call(lambda: getattr(e, other))
        out[f"{name} the list handed out earlier"] = call(lambda: held)
        out[f"{name} snapshot"] = call(lambda: e.snapshot()["schema_version"])
        out[f"{name} del again"] = call(lambda: delattr(e, name))
        out[f"{name} reassign"] = call(lambda: setattr(e, name, []))
        out[f"{name} after reassign"] = call(lambda: getattr(e, name))
        out[f"{name} snapshot after reassign"] = call(lambda: e.snapshot()["schema_version"])
        out[f"{name} append after reassign"] = call(lambda: getattr(e, name).append({"text": "x"}) or len(getattr(e, name)))
        out[f"{name} del after reassign"] = call(lambda: delattr(e, name))
        out[f"{name} hasattr after the second del"] = call(lambda: hasattr(e, name))
        out[f"{name} reassign a non-empty list"] = call(lambda: setattr(e, name, [{"text": "y"}]))
        out[f"{name} len"] = call(lambda: len(getattr(e, name)))
        # The queue handed out before the delete keeps its items.
        f = engine()
        held = getattr(f, name)
        held.append({"text": "kept"})
        call(lambda: delattr(f, name))
        out[f"{name} old list keeps its item"] = call(lambda: [dict(i) if isinstance(i, dict) else repr(i) for i in held])
        call(lambda: setattr(f, name, []))
        out[f"{name} new list is not the old"] = call(lambda: getattr(f, name) is not held)
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
