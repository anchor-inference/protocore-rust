# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An integer past 64 bits planted in every field of a snapshot: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: field and place -> what the resume of
that snapshot and the snapshot after it say (``kept``, ``dropped``, or the
name of the error). ``test_resume_big_integer_fields.py`` runs it on the
reference interpreter and on the wheel and compares. The history, whose
messages hold host data, is asked on its own.
"""
from __future__ import annotations

import asyncio
import copy
import json
import sys
if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])
def engine():
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider, InMemorySkillStore, InMemoryToolRegistry)
    return QueryEngine(config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m", rc=LoopConstants(model_context_window=65536)),
      llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(), event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(), skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())


def main() -> dict:
    BIG = 2**70
    e = engine()
    base = copy.deepcopy(e.snapshot())
    out = {}
    def walk(v, path):
        # yield containers to plant a big int in
        if isinstance(v, dict):
            yield path, v
            for k, x in list(v.items()): yield from walk(x, path + [k])
        elif isinstance(v, list):
            yield path, v
            for i, x in enumerate(v): yield from walk(x, path + [i])
    for key, value in base.items():
        plants = []
        if isinstance(value, dict): plants.append(("dict-key", [key], "put"))
        if isinstance(value, list): plants.append(("list-item", [key], "append"))
        if value is None or isinstance(value, (int, str, float)): plants.append(("scalar", [key], "replace"))
        for kind, path, how in plants:
            snap = copy.deepcopy(base)
            if how == "put": snap[key]["zz_big"] = BIG
            elif how == "append": snap[key].append(BIG)
            else: snap[key] = BIG
            e2 = engine()
            try:
                asyncio.run(e2.resume_from_snapshot(snap))
            except Exception as err:
                out[f"{key}:{kind}"] = "resume raised " + type(err).__name__
                continue
            try:
                s2 = e2.snapshot()
                got = s2[key]
                ok = (got.get("zz_big") == BIG) if how == "put" else (BIG in got if how == "append" else got == BIG)
                out[f"{key}:{kind}"] = "kept" if ok else "dropped"
            except Exception as err:
                out[f"{key}:{kind}"] = "snapshot raised " + type(err).__name__



    # the history holds host data: a message's metadata and its blocks'
    from protocore.contracts.types import Message, TextBlock, ToolResultBlock

    def history_case(name, message):
        snap = copy.deepcopy(base)
        snap["history"] = [message]
        e2 = engine()
        try:
            asyncio.run(e2.resume_from_snapshot(snap))
            again = e2.snapshot()["history"][0]
            out[name] = json.dumps(again, sort_keys=True, default=str).count(str(BIG)) if False else (
                "kept" if str(BIG) in json.dumps(again["metadata"] if "metadata" in again else again, default=repr) else "dropped")
            out[name + ": in the engine's own"] = repr(e2.history[0].metadata)[:80] if "metadata" in again else "no metadata"
        except Exception as err:
            out[name] = "resume raised " + type(err).__name__

    plain = Message(role="user", content_blocks=[TextBlock(text="x")]).model_dump(mode="json")
    history_case("history: message metadata", {**plain, "metadata": {"n": BIG}})
    history_case("history: nested metadata", {**plain, "metadata": {"a": [{"n": -BIG}]}})
    block = ToolResultBlock(tool_call_id="c", content="x").model_dump(mode="json")
    history_case("history: block metadata", {**plain, "content_blocks": [{**block, "metadata": {"n": BIG}}]})
    history_case("history: reasoning items", {**plain, "reasoning_items": [{"n": BIG}]})
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
