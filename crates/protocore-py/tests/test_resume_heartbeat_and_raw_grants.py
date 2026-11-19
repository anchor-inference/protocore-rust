# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A snapshot whose ``last_heartbeat_ms`` is not 0, or whose
``session_grants`` holds what is not a row, is resumed as the pin resumes it.

The pin restores ``int(snapshot.get("last_heartbeat_ms", 0))`` and keeps a
grant that is not a ``dict`` as itself (``CommandGrant.from_dict(item) if
isinstance(item, dict) else item``); its next snapshot writes both back. The
four cases are the ones of the snapshot corpus where the engine refused with
``UnbuiltError`` instead. The same test passes on the pin.
"""
from __future__ import annotations

import asyncio
import copy

import pytest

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
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=65536)),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _resumed(key: str, value: object) -> QueryEngine:
    snapshot = copy.deepcopy(_engine().snapshot())
    snapshot[key] = value
    engine = _engine()
    asyncio.run(engine.resume_from_snapshot(snapshot))
    return engine


@pytest.mark.parametrize(("value", "stamp"), [(-1, -1), (1.5, 1), (True, 1), (1_700_000_000_123, 1_700_000_000_123)])
def test_a_heartbeat_is_restored_as_int_and_written_back(value: object, stamp: int) -> None:
    engine = _resumed("last_heartbeat_ms", value)
    assert engine.last_heartbeat_ms == stamp and type(engine.last_heartbeat_ms) is int
    assert engine.snapshot()["last_heartbeat_ms"] == stamp


def test_a_heartbeat_the_host_sets_is_what_the_snapshot_writes() -> None:
    engine = _engine()
    engine.last_heartbeat_ms = 42
    assert engine.last_heartbeat_ms == 42
    assert engine.snapshot()["last_heartbeat_ms"] == 42


def test_a_heartbeat_int_refuses_is_refused_as_int_refuses_it() -> None:
    with pytest.raises(ValueError, match="invalid literal for int"):
        _resumed("last_heartbeat_ms", "garbage")


def test_grants_that_are_not_rows_travel_as_themselves() -> None:
    engine = _resumed("session_grants", "garbage")
    assert list(engine.session_grants) == list("garbage")
    assert engine.snapshot()["session_grants"] == list("garbage")


def test_a_row_is_read_into_a_grant_beside_what_is_not_one() -> None:
    from protocore.runtime.permission_widen import CommandGrant

    engine = _resumed("session_grants", [{"kind": "program", "value": "git"}, "raw", 7, ["x"]])
    grants = list(engine.session_grants)
    assert isinstance(grants[0], CommandGrant) and (grants[0].kind, grants[0].value) == ("program", "git")
    assert grants[1:] == ["raw", 7, ["x"]]
    assert engine.snapshot()["session_grants"] == [{"kind": "program", "value": "git"}, "raw", 7, ["x"]]
