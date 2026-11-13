# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``_apply_updated_input`` on the native engine.

The corrected call rewrites the parked ``tool_use`` block and the
fingerprint of the run's open intent for that call, so the pause check
accepts the call the operator fixed. The intent is found with the
``find_intent`` the module holds (``query.py:11092``): a host that replaced it
is the one asked.
"""
from __future__ import annotations

import json
from typing import Any

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, ToolUseBlock
from protocore.runtime import query
from protocore.runtime.intent import commit_intent, find_intent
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
    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
            tool_rules_mark_key="k", rc=LoopConstants(),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.history.append(
        Message(
            role=MessageRole.assistant,
            content_blocks=[ToolUseBlock(tool_call_id="w1", name="Write", arguments_json=json.dumps({"p": 1}))],
        )
    )
    engine.open_intents.append(
        commit_intent(tool_name="Write", tool_call_id="w1", rc=engine.config.rc, arguments={"p": 1})
    )
    return engine


def _fingerprints(engine: QueryEngine) -> list[str]:
    return [item["arguments_fingerprint"] for item in engine.snapshot()["open_intents"]]


def test_the_open_intent_of_the_corrected_call_takes_the_new_fingerprint() -> None:
    engine = _engine()
    before = _fingerprints(engine)
    call = query._tool_call_from_history(engine, "w1")
    corrected = query._apply_updated_input(engine, call, {"p": 2})
    assert corrected.arguments == {"p": 2}
    expected = query._intent_fingerprint("Write", {"p": 2})
    assert _fingerprints(engine) == [expected] != before
    assert engine.open_intents[0].arguments_fingerprint == expected
    assert query._tool_call_from_history(engine, "w1").arguments == {"p": 2}


def test_a_replaced_find_intent_is_the_one_asked(monkeypatch: Any) -> None:
    engine = _engine()
    asked: list[str] = []

    def finding(intents: Any, call_id: str) -> Any:
        asked.append(call_id)
        return find_intent(intents, call_id)

    monkeypatch.setattr(query, "find_intent", finding)
    call = query._tool_call_from_history(engine, "w1")
    query._apply_updated_input(engine, call, {"p": 3})
    assert asked == ["w1"]
    assert _fingerprints(engine) == [query._intent_fingerprint("Write", {"p": 3})]
