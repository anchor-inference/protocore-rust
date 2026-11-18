# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``snapshot()["compaction"]["summarised_turn_ids"]`` in the pin's order.

The pin lists its ``set`` (``list(self.compaction_state.summarised_turn_ids)``,
``query_engine.py:3222``): the interpreter's iteration order, which follows the
string hash. The engine keeps the ids in the order they were summarised and the
snapshot lists a ``set`` made of them in that order, so the list is the one the
pin's set gives in this process. The same test passes on the pin.
"""
from __future__ import annotations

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


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 rc=LoopConstants()),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_the_ids_are_listed_as_the_pin_s_set_lists_them() -> None:
    ids = [f"turn-{n:03d}-anchor" for n in (17, 3, 40, 1, 25, 9, 33, 12, 7, 28, 5, 19, 2, 36, 11)]
    engine = _engine()
    expected: set[str] = set()
    for item in ids:
        engine.compaction_state.summarised_turn_ids.add(item)
        expected.add(item)
    listed = engine.snapshot()["compaction"]["summarised_turn_ids"]
    assert listed == list(expected)
    assert sorted(listed) == sorted(ids)
